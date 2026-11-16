//! Served methods. One catalogue supplies Rust names and opt-in
//! schema metadata (and therefore the bridge's method/params/result map).
//! This describes successful replies, not authorization or lifecycle policy.

#[cfg(feature = "codegen")]
use super::*;
#[cfg(feature = "codegen")]
use crate::{
    agent::*, attach::*, control::*, delivery::*, history::*, interaction::*, mcp::*, workspace::*,
};

macro_rules! methods {
    ($($constant:ident: $wire:literal, $params:ty => $result:ty;)*) => {
        $(pub const $constant: &str = $wire;)*

        /// All served methods, including connection-scoped handlers; for
        /// catalogue checks (the `codegen` feature, which tests enable).
        #[cfg(feature = "codegen")]
        pub const ALL: &[&str] = &[$($constant,)*];

        #[cfg(feature = "codegen")]
        pub(crate) fn schemas(generator: &mut schemars::SchemaGenerator) -> serde_json::Value {
            serde_json::json!({$($wire: {
                "constant": stringify!($constant),
                "params": generator.subschema_for::<$params>(),
                "result": generator.subschema_for::<$result>(),
            },)*})
        }
    };
}

methods! {
    HELLO: "hello", Hello => DaemonInfo;
    TUI_PRESENCE: "tui.presence", TuiPresenceParams => Empty;
    DAEMON_STATUS: "daemon.status", Empty => DaemonStatus;
    DAEMON_SHUTDOWN: "daemon.shutdown", Empty => Empty;
    DIRECTOR_ENSURE: "director.ensure", Empty => SpawnResult;
    DIRECTOR_NEW: "director.new", Empty => SpawnResult;
    AGENTS_LIST: "agents.list", Empty => Vec<AgentRow>;
    AGENTS_GET: "agents.get", IdParams => AgentDetail;
    AGENTS_RESOLVE: "agents.resolve", ResolveParams => AgentRow;
    AGENTS_SPAWN: "agents.spawn", SpawnSpec => SpawnResult;
    AGENTS_SEND: "agents.send", SendParams => Disposition;
    AGENTS_RESULT: "agents.result", ResultParams => Option<AgentResult>;
    AGENTS_WAIT: "agents.wait", WaitParams => WaitResult;
    AGENTS_COMMANDS: "agents.commands", IdParams => Vec<AgentCommand>;
    AGENTS_COMPACT: "agents.compact", CompactParams => CompactResult;
    AGENTS_CONFIGURE: "agents.configure", ConfigureParams => ConfigureResult;
    AGENTS_MODELS: "agents.models", IdParams => ModelsResult;
    AGENTS_CONTROL: "agents.control", AgentControlParams => AgentControlResult;
    AGENTS_INTERRUPT: "agents.interrupt", IdParams => InterruptResult;
    AGENTS_DEQUEUE: "agents.dequeue", IdParams => InterruptResult;
    AGENTS_STOP: "agents.stop", StopParams => Empty;
    AGENTS_REMOVE: "agents.remove", RemoveParams => RemoveResult;
    AGENTS_RESUME: "agents.resume", IdParams => Empty;
    WORKSPACES_DIFF: "workspaces.diff", IdParams => String;
    WORKSPACES_FORGET: "workspaces.forget", ForgetWorkspaceParams => ForgetWorkspaceResult;
    ATTACH_BEGIN: "attach.begin", AttachBeginParams => AttachResult;
    ATTACH_END: "attach.end", AttachEndParams => AttachStatus;
    ATTACH_RELEASE: "attach.release", IdParams => AttachStatus;
    ATTACH_STATUS: "attach.status", IdParams => Option<AttachStatus>;
    TRANSCRIPT_GET: "transcript.get", TranscriptParams => TranscriptPage;
    EVENTS_SUBSCRIBE: "events.subscribe", SubscribeParams => Empty;
    REQUESTS_LIST: "requests.list", RequestsListParams => Vec<InteractionRequest>;
    REQUESTS_RESPOND: "requests.respond", RespondParams => Empty;
    REQUESTS_ACK: "requests.ack", RequestsAckParams => Empty;
    DELIVERIES_ACK: "deliveries.ack", DeliveryAckParams => Empty;
    MCP_CATALOG: "mcp.catalog", McpCatalogParams => Vec<McpCatalogEntry>;
}
