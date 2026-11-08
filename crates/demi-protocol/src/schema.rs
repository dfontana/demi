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
use crate::mcp::{McpCatalogEntry, McpCatalogParams};
use crate::workspace::{ForgetWorkspaceParams, WorkspaceParams};
use schemars::JsonSchema;

/// Root of the exported schema; one field per top-level wire type.
#[expect(dead_code, reason = "schema root fields register top-level wire types")]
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
    wait_params: WaitParams,
    wait_result: WaitResult,
    result_params: ResultParams,
    agent_result: AgentResult,
    delivery: Delivery,
    deliveries_claim: DeliveriesClaim,
    delivery_ack_params: DeliveryAckParams,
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

fn schema() -> schemars::Schema {
    let mut generator = schemars::SchemaGenerator::default();
    // Register the established vocabulary first to keep snapshot ordering stable.
    let mut schema = generator.root_schema_for::<DemiProtocol>();
    let methods = crate::daemon::method::schemas(&mut generator);
    schema.insert("$defs".into(), generator.take_definitions(true).into());
    schema.insert("x-daemon-methods".into(), methods);
    schema
}

/// The schema as a JSON value, shared by the JSON and TypeScript exporters.
pub fn value() -> serde_json::Value {
    schema().into()
}

/// The schema as pretty JSON with a trailing newline.
pub fn json() -> String {
    // Preserve schemars' keyword ordering in the committed JSON snapshot.
    let mut out = serde_json::to_string_pretty(&schema()).expect("schema serializes");
    out.push('\n');
    out
}
