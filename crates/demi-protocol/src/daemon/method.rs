//! Served methods. One catalogue supplies Rust names and opt-in
//! schema metadata (and therefore the bridge's method/params/result map).
//! This describes successful replies, not authorization or lifecycle policy.

#[cfg(feature = "codegen")]
use super::*;
#[cfg(feature = "codegen")]
use crate::{
    agent::*, attach::*, board::*, cache::*, control::*, delivery::*, history::*, interaction::*,
    mcp::*, review::*, workspace::*,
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
            let mut methods = serde_json::Map::new();
            $(
                methods.insert(
                    $wire.to_owned(),
                    serde_json::json!({
                        "constant": stringify!($constant),
                        "params": generator.subschema_for::<$params>(),
                        "result": generator.subschema_for::<$result>(),
                    }),
                );
            )*
            serde_json::Value::Object(methods)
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
    DIRECTOR_CREATE: "director.create", DirectorCreateParams => SpawnResult;
    DIRECTOR_REPOS: "director.repos", Empty => Vec<DirectorRepo>;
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
    CACHE_LIST: "cache.list", Empty => CacheListResult;
    CACHE_PRUNE: "cache.prune", CachePruneParams => CachePruneResult;
    ATTACH_BEGIN: "attach.begin", AttachBeginParams => AttachResult;
    ATTACH_END: "attach.end", AttachEndParams => AttachStatus;
    ATTACH_RELEASE: "attach.release", IdParams => AttachStatus;
    ATTACH_STATUS: "attach.status", IdParams => Option<AttachStatus>;
    TRANSCRIPT_GET: "transcript.get", TranscriptParams => TranscriptPage;
    EVENTS_SUBSCRIBE: "events.subscribe", SubscribeParams => Empty;
    REQUESTS_LIST: "requests.list", RequestsListParams => Vec<InteractionRequest>;
    REQUESTS_RESPOND: "requests.respond", RespondParams => Empty;
    BRIDGE_ACK: "bridge.ack", BridgeAckParams => Empty;
    MCP_CATALOG: "mcp.catalog", McpCatalogParams => Vec<McpCatalogEntry>;
    REVIEW_LIST: "review.list", Empty => Vec<ReviewSummary>;
    REVIEW_GET: "review.get", ReviewGetParams => ReviewDetail;
    REVIEW_CREATE: "review.create", ReviewCreateParams => ReviewSummary;
    REVIEW_PUBLISH: "review.publish", ReviewPublishParams => ReviewRound;
    REVIEW_LEAD_PUBLISH: "review.lead_publish", ReviewLeadPublishParams => ReviewLeadPublishResult;
    REVIEW_RECORD: "review.record", ReviewRecordParams => ReviewDetail;
    REVIEW_BIND: "review.bind", ReviewBindParams => ReviewSummary;
    BOARDS_THREADS: "boards.threads", BoardThreadsParams => BoardPage<BoardThreadSummary>;
    BOARDS_THREAD: "boards.thread", BoardThreadParams => BoardThreadPage;
    BOARDS_POST: "boards.post", BoardPostParams => BoardPostReceipt;
    BOARDS_REPOS: "boards.repos", Empty => Vec<RepoBoard>;
    BOARDS_REPO_THREADS: "boards.repoThreads", RepoThreadsParams => BoardPage<RepoThreadSummary>;
    BOARDS_REPO_THREAD: "boards.repoThread", RepoThreadParams => BoardThreadPage<RepoThreadSummary>;
    BOARDS_REPO_POST: "boards.repoPost", RepoPostParams => RepoPostReceipt;
}
