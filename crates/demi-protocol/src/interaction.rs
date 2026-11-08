//! Inbox requests (DESIGN §7, §11).
//!
//! Permission prompts are ACP `session/request_permission`; every other
//! question (Pi select/confirm/input/editor dialogs, Claude AskUserQuestion,
//! elicitation) is an ACP form elicitation.

use crate::acp::{
    CreateElicitationRequest, CreateElicitationResponse, RequestPermissionRequest,
    RequestPermissionResponse,
};
use crate::ids::{AgentId, RequestId, Timestamp};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", content = "request", rename_all = "snake_case")]
pub enum RequestBody {
    Permission(RequestPermissionRequest),
    Elicitation(CreateElicitationRequest),
}

/// An open question from an agent. It goes to the agent's parent first and
/// appears in the owner's inbox at the same time. Demi sets no timeout of its
/// own; a harness-imposed dialog timeout can expire the request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct InteractionRequest {
    pub id: RequestId,
    pub agent_id: AgentId,
    pub created_at: Timestamp,
    /// The harness's own id (Pi ui-request id, Claude request_id), for the reply.
    pub native_id: String,
    pub body: RequestBody,
}

/// An open request offered to the agent's parent. The owner's inbox continues
/// to read the underlying `InteractionRequest` rows independently.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RoutedRequest {
    pub request: InteractionRequest,
    pub agent_name: String,
}

/// `requests.claim`: routed questions for an attached parent's bridge.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RequestsClaim {
    pub requests: Vec<RoutedRequest>,
}

/// `requests.ack`: requests handed to Pi in one accepted custom message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RequestsAckParams {
    pub ids: Vec<RequestId>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", content = "response", rename_all = "snake_case")]
pub enum InteractionResponse {
    Permission(RequestPermissionResponse),
    Elicitation(CreateElicitationResponse),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CloseOutcome {
    Answered,
    Cancelled,
    /// The harness process died with the dialog open (resume after a crash),
    /// or the harness-imposed dialog timeout elapsed.
    Expired,
}
