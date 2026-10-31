//! JSON Schema export. `schema/demi-protocol.schema.json` is generated from
//! here, and the bridge's TypeScript types from that ([`crate::ts`]).

use crate::agent::{AgentRow, SpawnSpec};
use crate::attach::{AttachBeginParams, AttachEndParams, AttachResult, AttachStatus};
use crate::control::{
    AgentCommand, AgentControl, AgentControlParams, AgentControlResult, CommandAction,
    CompactParams, CompactResult, ConfigureParams, ConfigureResult, ModelsResult, SessionContext,
    SessionStats, SessionTokens,
};
use crate::daemon::{
    AgentDetail, DaemonInfo, DaemonStatus, DesktopEnvironment, Disposition, Hello, IdParams,
    InterruptResult, Notification, NotificationSettings, RequestsListParams, RespondParams,
    RpcRequest, RpcResponse, SendParams, SpawnResult, StopParams, SubscribeParams,
    TranscriptResult, TuiPresenceParams,
};
use crate::delivery::{
    AgentResult, DeliveriesClaim, Delivery, DeliveryAckParams, ResultParams, WaitParams, WaitResult,
};
use crate::event::{EventEnvelope, TranscriptEntry};
use crate::history::{RemoveParams, RemoveResult, TranscriptPage, TranscriptParams};
use crate::interaction::{
    InteractionRequest, InteractionResponse, RequestsAckParams, RequestsClaim, RoutedRequest,
};
use crate::profile::{McpCatalogEntry, McpCatalogParams, ProfilesList};
use crate::workspace::{ForgetWorkspaceParams, WorkspaceParams};
use schemars::JsonSchema;

/// Root of the exported schema; one field per top-level wire type.
#[allow(dead_code)]
#[derive(JsonSchema)]
#[serde(rename_all = "camelCase")]
struct DemiProtocol {
    hello: Hello,
    desktop_environment: DesktopEnvironment,
    notification_settings: NotificationSettings,
    tui_presence_params: TuiPresenceParams,
    attach_begin_params: AttachBeginParams,
    attach_end_params: AttachEndParams,
    attach_result: AttachResult,
    attach_status: AttachStatus,
    daemon_info: DaemonInfo,
    spawn_spec: SpawnSpec,
    agent_row: AgentRow,
    event_envelope: EventEnvelope,
    transcript_entry: TranscriptEntry,
    interaction_request: InteractionRequest,
    interaction_response: InteractionResponse,
    routed_request: RoutedRequest,
    requests_claim: RequestsClaim,
    requests_ack_params: RequestsAckParams,
    rpc_request: RpcRequest,
    rpc_response: RpcResponse,
    notification: Notification,
    id_params: IdParams,
    send_params: SendParams,
    disposition: Disposition,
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
    requests_list_params: RequestsListParams,
    // M2 (protocol 4): defined, not yet served.
    wait_params: WaitParams,
    wait_result: WaitResult,
    result_params: ResultParams,
    agent_result: AgentResult,
    delivery: Delivery,
    deliveries_claim: DeliveriesClaim,
    delivery_ack_params: DeliveryAckParams,
    profiles_list: ProfilesList,
    mcp_catalog_params: McpCatalogParams,
    mcp_catalog_entry: McpCatalogEntry,
    agent_command: AgentCommand,
    command_action: CommandAction,
    agent_control: AgentControl,
    agent_control_params: AgentControlParams,
    agent_control_result: AgentControlResult,
    session_stats: SessionStats,
    session_tokens: SessionTokens,
    session_context: SessionContext,
    compact_params: CompactParams,
    compact_result: CompactResult,
    configure_params: ConfigureParams,
    configure_result: ConfigureResult,
    models_result: ModelsResult,
}

/// The schema as pretty JSON with a trailing newline.
pub fn json() -> String {
    let schema = schemars::schema_for!(DemiProtocol);
    let mut out = serde_json::to_string_pretty(&schema).expect("schema serializes");
    out.push('\n');
    out
}
