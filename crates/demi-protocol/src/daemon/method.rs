//! Served methods. One catalogue supplies Rust names and opt-in
//! schema metadata (and therefore the bridge's method/params/result map).
//! This describes successful replies, not authorization or lifecycle policy.

#[cfg(feature = "codegen")]
use super::*;
#[cfg(feature = "codegen")]
use crate::{
    agent::*, artifact::*, attach::*, attachment::*, authority::*, board::*, cache::*, chat::*,
    control::*, delivery::*, history::*, ids::AgentId, interaction::*, mcp::*, panel::*,
    project::*, topics::*, workspace::*,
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
    TUI_PRESENCE: "tui.presence", TuiPresence => Empty;
    // First request after a modern owner TUI hello, on a dedicated socket.
    // The caller has negotiated OSC 99 o=unfocused on this terminal path.
    TUI_ALERTS_SUBSCRIBE: "tui.alerts.subscribe", TuiAlertsSubscribeParams => Empty;
    DAEMON_STATUS: "daemon.status", Empty => DaemonStatus;
    DAEMON_SHUTDOWN: "daemon.shutdown", Empty => Empty;
    DIRECTOR_ENSURE: "director.ensure", Empty => SpawnResult;
    DIRECTOR_NEW: "director.new", Empty => SpawnResult;
    DIRECTOR_FRESH: "director.fresh", crate::conversation::FreshParams => crate::conversation::FreshResult;
    DIRECTOR_CREATE: "director.create", DirectorCreateParams => SpawnResult;
    DIRECTOR_PRIOR_SESSIONS: "director.priorSessions", crate::conversation::PriorSessionsParams => crate::conversation::PriorSessions;
    DIRECTOR_REPOS: "director.repos", Empty => Vec<DirectorRepo>;
    PROJECT_LAUNCH_OPTIONS: "project.launchOptions", ProjectLaunchOptionsParams => ProjectLaunchOptions;
    PROJECT_CREATE: "project.create", ProjectCreateParams => ProjectCreated;
    PROJECT_CREATE_STATUS: "project.createStatus", ProjectCreateStatusParams => Option<ProjectCreated>;
    PROJECT_RENAME: "project.rename", ProjectRenameParams => ProjectRenamed;
    PROJECT_RECOVER_HELD: "project.recoverHeld", ProjectRecoverHeldParams => InterruptResult;
    PROJECT_RECOVER_HELD_STATUS: "project.recoverHeldStatus", ProjectRecoverHeldParams => Option<InterruptResult>;
    PROJECT_AUTHORITY: "project.authority", ProjectAuthorityParams => ProjectAuthorityResult;
    PROJECT_TAKE: "project.take", TakeParams => TransferReceipt;
    PROJECT_TAKE_QUIET: "project.takeQuiet", TakeParams => TransferReceipt;
    PROJECT_TAKE_ARCHIVE: "project.takeArchive", TakeArchiveParams => TransferReceipt;
    PROJECT_HANDBACK_LIVE: "project.handbackLive", HandbackQuietParams => TransferReceipt;
    PROJECT_HANDBACK: "project.handback", HandbackParams => TransferReceipt;
    PROJECT_HANDBACK_QUIET: "project.handbackQuiet", HandbackQuietParams => TransferReceipt;
    PROJECT_NEW_LEAD_REPLIES: "project.newLeadReplies", NewLeadRepliesParams => Vec<AgentId>;
    PROJECT_SEE_LEAD_REPLIES: "project.seeLeadReplies", SeeLeadRepliesParams => Empty;
    PROJECT_LEAD_REPLY_HISTORY: "project.leadReplyHistory", LeadRepliesParams => LeadReplyHistoryPage;
    PROJECT_TOPICS: "project.topics", TopicScope => Vec<ProjectTopic>;
    PROJECT_TOPIC_CREATE: "project.topicCreate", TopicCreateParams => ProjectTopic;
    PROJECT_TOPIC_HISTORY: "project.topicHistory", TopicHistoryParams => TopicHistoryPage;
    PROJECT_TOPIC_SEND: "project.topicSend", TopicSendParams => Disposition;
    DIRECTOR_TOPICS: "director.topics", DirectorTopicsParams => DirectorTopicsPage;
    DIRECTOR_TOPIC_HISTORY: "director.topicHistory", DirectorTopicHistoryParams => TopicHistoryPage;
    DIRECTOR_TOPIC_SEND: "director.topicSend", DirectorTopicSendParams => Disposition;
    DIRECTOR_TOPIC_RENAME: "director.topicRename", DirectorTopicRenameParams => DirectorTopic;
    DIRECTOR_TOPIC_LINK: "director.topicLink", DirectorTopicLinkParams => DirectorTopic;
    PROJECT_UPDATE_CHECKPOINTS: "project.updateCheckpoints", ProjectUpdatesParams => Vec<ProjectUpdate>;
    PROJECT_ACK_UPDATES: "project.ackUpdates", AckUpdatesParams => Vec<ObservedUpdate>;
    PROJECT_REPORT: "project.report", AckUpdatesParams => LeadReplyHistoryPage;
    PROJECT_DISMISS_HANDOFF: "project.dismissHandoff", HandoffTarget => ();
    PROJECT_REPLY_HANDOFF: "project.replyHandoff", HandoffReplyParams => Disposition;
    CHAT_STATE: "chat.state", ChatStateParams => ChatState;
    CHAT_STATE_V2: "chat.stateV2", ChatStateParams => ChatStateV2;
    CHAT_SET_PRESENTATION: "chat.setPresentation", SetChatPresentationParams => Empty;
    CHAT_SET_BLOCK_SEEN: "chat.setBlockSeen", SetChatBlockSeenParams => Empty;
    AGENTS_LIST: "agents.list", Empty => Vec<AgentRow>;
    AGENTS_GET: "agents.get", IdParams => AgentDetail;
    AGENTS_RESOLVE: "agents.resolve", ResolveParams => AgentRow;
    AGENTS_SPAWN: "agents.spawn", SpawnSpec => SpawnResult;
    AGENTS_SEND: "agents.send", AuthorityParams<SendParams> => Disposition;
    AGENTS_SEND_READY: "agents.sendReady", SendReadyParams => SendReadiness;
    AGENTS_CLEANUP_PLAN: "agents.cleanupPlan", IdParams => CleanupPlan;
    ATTACHMENTS_BEGIN: "attachments.begin", AttachmentBeginParams => AttachmentBatch;
    ATTACHMENTS_BEGIN_PROJECT: "attachments.beginProject", ProjectAttachmentBeginParams => AttachmentBatch;
    ATTACHMENTS_RETAIN_PROJECTS: "attachments.retainProjects", Vec<AttachmentDraft> => Vec<AttachmentDraft>;
    ATTACHMENTS_WRITE: "attachments.write", AttachmentWriteParams => Empty;
    ATTACHMENTS_COMMIT: "attachments.commit", AttachmentBatch => Vec<AttachmentRef>;
    ATTACHMENTS_CANCEL: "attachments.cancel", AttachmentBatch => Empty;
    ATTACHMENTS_SEND: "attachments.send", AttachmentSendParams => Disposition;
    AGENTS_RESULT: "agents.result", ResultParams => Option<AgentResult>;
    AGENTS_WAIT: "agents.wait", WaitParams => WaitResult;
    AGENTS_COMMANDS: "agents.commands", IdParams => Vec<AgentCommand>;
    AGENTS_COMPACT: "agents.compact", CompactParams => CompactResult;
    AGENTS_CONFIGURE: "agents.configure", ConfigureParams => ConfigureResult;
    AGENTS_MODELS: "agents.models", IdParams => ModelsResult;
    AGENTS_SCOPED_MODELS: "agents.scopedModels", IdParams => ScopedModels;
    AGENTS_CONTROL: "agents.control", AgentControlParams => AgentControlResult;
    AGENTS_INTERRUPT: "agents.interrupt", InterruptParams => InterruptResult;
    AGENTS_DEQUEUE: "agents.dequeue", IdParams => InterruptResult;
    AGENTS_STOP: "agents.stop", StopParams => Empty;
    AGENTS_PARK_IDLE: "agents.parkIdle", IdParams => Empty;
    AGENTS_UNPARK: "agents.unpark", IdParams => UnparkResult;
    AGENTS_REMOVE: "agents.remove", RemoveParams => RemoveResult;
    AGENTS_RESUME: "agents.resume", ResumeParams => ResumeResult;
    WORKSPACES_DIFF: "workspaces.diff", IdParams => String;
    WORKSPACES_UNLANDED_REVIEW_TARGET: "workspaces.unlandedReviewTarget", ReviewTargetParams => Option<ReviewTarget>;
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
    REQUESTS_RESPOND: "requests.respond", AuthorityParams<RespondParams> => Empty;
    PANEL_CALL: "panel.call", PanelCall => PanelReply;
    BRIDGE_PANEL_REPLY: "bridge.panelReply", BridgePanelReply => Empty;
    BRIDGE_PANEL_SETTLE: "bridge.panelSettle", BridgePanelSettle => Empty;
    BRIDGE_ACK: "bridge.ack", BridgeAckParams => Empty;
    BRIDGE_MODEL_SCOPE_REPLY: "bridge.modelScopeReply", ModelScopeReply => Empty;
    BRIDGE_REPORT_CHECK: "bridge.reportCheck", ReportCheckParams => Option<ReportCheck>;
    MCP_CATALOG: "mcp.catalog", McpCatalogParams => Vec<McpCatalogEntry>;
    PROJECT_MCP_CATALOG: "project.mcpCatalog", ProjectMcpCatalogParams => ProjectMcpCatalog;
    BOARDS_THREADS: "boards.threads", BoardThreadsParams => BoardPage<BoardThreadSummary>;
    BOARDS_THREAD: "boards.thread", BoardThreadParams => BoardThreadPage;
    BOARDS_POST: "boards.post", BoardPostParams => BoardPostReceipt;
    BOARDS_REPOS: "boards.repos", Empty => Vec<RepoBoard>;
    BOARDS_REPO_THREADS: "boards.repoThreads", RepoThreadsParams => BoardPage<RepoThreadSummary>;
    BOARDS_REPO_THREAD: "boards.repoThread", RepoThreadParams => BoardThreadPage<RepoThreadSummary>;
    BOARDS_REPO_POST: "boards.repoPost", RepoPostParams => RepoPostReceipt;
    ARTIFACTS_PUBLISH: "artifacts.publish", ArtifactPublishParams => ArtifactPublishResult;
    ARTIFACTS_LIST: "artifacts.list", ArtifactListParams => ArtifactListResult;
    ARTIFACTS_REMOVE: "artifacts.remove", ArtifactRemoveParams => ArtifactRemoveResult;
    ARTIFACTS_UNPUBLISH: "artifacts.unpublish", ArtifactUnpublishParams => ArtifactUnpublishResult;
}
