//! JSON Schema export. `schema/demi-protocol.schema.json` is generated from
//! here and is the input for the bridge's TypeScript types.

use crate::agent::{AgentRow, SpawnSpec};
use crate::attach::{
    AttachBeginParams, AttachEndParams, AttachResult, AttachStatus, SessionTraceRecord,
};
use crate::daemon::{
    AgentDetail, DaemonInfo, DaemonStatus, Hello, IdParams, InterruptResult, Notification,
    RespondParams, RpcRequest, RpcResponse, SendParams, SpawnResult, StopParams, SubscribeParams,
    TranscriptResult,
};
use crate::event::{EventEnvelope, TranscriptEntry};
use crate::history::{RemoveParams, RemoveResult, TranscriptPage, TranscriptParams};
use crate::interaction::{InteractionRequest, InteractionResponse};
use crate::workspace::{ForgetWorkspaceParams, WorkspaceParams};
use schemars::JsonSchema;

/// Root of the exported schema; one field per top-level wire type.
#[allow(dead_code)]
#[derive(JsonSchema)]
#[serde(rename_all = "camelCase")]
struct DemiProtocol {
    hello: Hello,
    attach_begin_params: AttachBeginParams,
    attach_end_params: AttachEndParams,
    attach_result: AttachResult,
    attach_status: AttachStatus,
    session_trace_record: SessionTraceRecord,
    daemon_info: DaemonInfo,
    spawn_spec: SpawnSpec,
    agent_row: AgentRow,
    event_envelope: EventEnvelope,
    transcript_entry: TranscriptEntry,
    interaction_request: InteractionRequest,
    interaction_response: InteractionResponse,
    rpc_request: RpcRequest,
    rpc_response: RpcResponse,
    notification: Notification,
    id_params: IdParams,
    send_params: SendParams,
    stop_params: StopParams,
    respond_params: RespondParams,
    subscribe_params: SubscribeParams,
    spawn_result: SpawnResult,
    interrupt_result: InterruptResult,
    transcript_result: TranscriptResult,
    transcript_params: TranscriptParams,
    transcript_page: TranscriptPage,
    remove_params: RemoveParams,
    remove_result: RemoveResult,
    agent_detail: AgentDetail,
    daemon_status: DaemonStatus,
    workspace_params: WorkspaceParams,
    forget_workspace_params: ForgetWorkspaceParams,
}

/// The schema as pretty JSON with a trailing newline.
pub fn json() -> String {
    let schema = schemars::schema_for!(DemiProtocol);
    let mut out = serde_json::to_string_pretty(&schema).expect("schema serializes");
    out.push('\n');
    out
}
