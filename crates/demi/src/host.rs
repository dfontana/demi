//! TUI host: connection lifetime/reconnection, not a second RPC API.

use std::collections::BTreeMap;

use demi_daemon::paths::Paths;
use demi_daemon::util::Result;
use demi_protocol::agent::Lifecycle;
use demi_protocol::artifact::{
    ARTIFACT_UNPUBLISH_CAPABILITY, ArtifactListParams, ArtifactListResult, ArtifactUnpublishParams,
    ArtifactUnpublishResult,
};
use demi_protocol::attachment::{
    AttachmentBatch, AttachmentBeginParams, AttachmentDraft, AttachmentRef, AttachmentSendParams,
    AttachmentWriteParams, PROJECT_CAPABILITY, ProjectAttachmentBeginParams,
};
use demi_protocol::authority::{
    AUTHORITY_CAPABILITY, AuthorityFence, AuthorityParams, HandbackQuietParams,
    LIVE_HANDOFF_CAPABILITY, ProjectAuthorityParams, ProjectAuthorityResult,
    QUIET_HANDBACK_CAPABILITY, QUIET_TAKE_CAPABILITY, TakeArchiveParams, TakeParams,
    TransferReceipt,
};
use demi_protocol::chat::{
    self, ChatState, ChatStateParams, SetChatBlockSeenParams, SetChatPresentationParams,
};
use demi_protocol::control::{
    AgentCommand, AgentControl, AgentControlParams, AgentControlResult, CompactParams,
    CompactResult, ConfigureResult, ModelsResult,
};
use demi_protocol::conversation::{FRESH_CAPABILITY, FreshParams, FreshResult};
use demi_protocol::daemon::{
    DirectorCreateParams, Disposition, EligibleParams, Empty, IdParams, InterruptParams,
    InterruptResult, NoEffect, Notification, RequestsListParams, RespondParams, ResumeParams,
    ResumeResult, RpcError, SendMode, SendParams, SpawnResult, StopMode, SubscribeParams,
    TREE_ELIGIBILITY_CAPABILITY, TREE_PARK_CAPABILITY, TUI_SETTLED_INPUT_CAPABILITY, UnparkResult,
    WriterReview, method,
};
use demi_protocol::history::{RemoveResult, RemoveWorkspace, TranscriptPage, TranscriptPosition};
use demi_protocol::ids::{AgentId, Cursor, RequestId};
use demi_protocol::interaction::InteractionResponse;
use demi_protocol::panel::{PanelCall, PanelOp, PanelReply};
use demi_protocol::project::{
    HandoffReplyParams, HandoffTarget, LIGHTWEIGHT_PROJECTS_CAPABILITY,
    PROJECT_LAUNCH_OPTIONS_CAPABILITY, PROJECT_MCP_CAPABILITY, PROJECT_REPOSITORY_CAPABILITY,
    ProjectCreateParams, ProjectCreated, ProjectRecoverHeldParams,
};
use demi_tui::{
    BoardRead, BoardReadResult, OperationError, OperationResult, TreeOperation, TreeReceipt,
};

use crate::client::{CallError, CallResult, inherited_agent_id};
use crate::{Client, attach, review::ReviewSlot};

mod desktop_alerts;

#[cfg(test)]
mod tests;

pub(super) struct TuiHost {
    paths: Paths,
    client: Option<Client>,
    review: ReviewSlot,
    panel_routes: BTreeMap<AgentId, BTreeMap<String, Option<String>>>,
}

impl TuiHost {
    pub(super) fn new(paths: Paths) -> Self {
        Self {
            paths,
            client: None,
            review: ReviewSlot::default(),
            panel_routes: BTreeMap::new(),
        }
    }

    fn rpc<T>(&mut self, call: impl FnOnce(&mut Client) -> CallResult<T>) -> Result<T> {
        self.operation(call).map_err(|error| match error {
            OperationError::NotAttempted(error)
            | OperationError::Refused(error)
            | OperationError::Unconfirmed(error) => error,
        })
    }

    fn operation<T>(
        &mut self,
        call: impl FnOnce(&mut Client) -> CallResult<T>,
    ) -> OperationResult<T> {
        if self.client.is_none() {
            self.client =
                Some(Client::connect_tui(&self.paths).map_err(OperationError::NotAttempted)?);
        }
        let result = call(self.client.as_mut().expect("connected")).map_err(operation_error);
        if result.is_err() {
            // The next call reconnects and says hello again; never replay the
            // failed operation, even when it might already have taken effect.
            if let Some(mut old) = self.client.take() {
                old.close();
            }
        }
        result
    }
}

fn require_director_fresh(client: &Client, paths: &Paths) -> CallResult<()> {
    if inherited_agent_id(paths).is_some() || !client.has_capability(FRESH_CAPABILITY) {
        return Err(CallError::not_attempted(
            "Fresh conversations unavailable on this connection",
        ));
    }
    Ok(())
}

fn require_owner_authority(client: &Client, paths: &Paths) -> CallResult<()> {
    if inherited_agent_id(paths).is_some() || !client.has_capability(AUTHORITY_CAPABILITY) {
        return Err(CallError::not_attempted(
            "Owner project authority unavailable on this connection",
        ));
    }
    Ok(())
}

fn require_live_handoff(client: &Client, paths: &Paths) -> CallResult<()> {
    require_owner_authority(client, paths)?;
    if !client.has_capability(LIVE_HANDOFF_CAPABILITY) {
        return Err(CallError::not_attempted(
            "Live project handoffs unavailable on this connection",
        ));
    }
    Ok(())
}

fn require_quiet_take(client: &Client, paths: &Paths) -> CallResult<()> {
    require_owner_authority(client, paths)?;
    if !client.has_capability(QUIET_TAKE_CAPABILITY) {
        return Err(CallError::not_attempted(
            "Take over is unavailable on this daemon",
        ));
    }
    Ok(())
}

fn require_quiet_handback(client: &Client, paths: &Paths) -> CallResult<()> {
    require_owner_authority(client, paths)?;
    if !client.has_capability(QUIET_HANDBACK_CAPABILITY) {
        return Err(CallError::not_attempted(
            "Hand back is unavailable on this daemon",
        ));
    }
    Ok(())
}

fn require_lightweight_projects(client: &Client, paths: &Paths) -> CallResult<()> {
    require_owner_authority(client, paths)?;
    if !client.has_capability(LIGHTWEIGHT_PROJECTS_CAPABILITY) {
        return Err(CallError::not_attempted(
            "Lightweight projects require a newer daemon",
        ));
    }
    Ok(())
}

fn require_project_launch_options(client: &Client, paths: &Paths) -> CallResult<()> {
    require_lightweight_projects(client, paths)?;
    if !client.has_capability(PROJECT_LAUNCH_OPTIONS_CAPABILITY) {
        return Err(CallError::not_attempted(
            "Explicit project model and thinking require a newer daemon",
        ));
    }
    Ok(())
}

fn require_project_mcp(client: &Client, paths: &Paths) -> CallResult<()> {
    require_lightweight_projects(client, paths)?;
    if !client.has_capability(PROJECT_MCP_CAPABILITY) {
        return Err(CallError::not_attempted(
            "Explicit project MCP choices require a newer daemon",
        ));
    }
    Ok(())
}

fn require_project_repository(client: &Client, paths: &Paths) -> CallResult<()> {
    require_lightweight_projects(client, paths)?;
    if !client.has_capability(PROJECT_REPOSITORY_CAPABILITY) {
        return Err(CallError::not_attempted(
            "A project repository requires a newer daemon",
        ));
    }
    Ok(())
}

fn require_director_topics(client: &Client) -> CallResult<()> {
    if client.has_capability(demi_protocol::topics::DIRECTOR_TOPICS_CAPABILITY) {
        Ok(())
    } else {
        Err(CallError::not_attempted(
            "Director topics require a newer daemon",
        ))
    }
}

fn require_reports(client: &Client) -> CallResult<()> {
    if !client.has_capability(demi_protocol::project::REPORTS_CAPABILITY) {
        return Err(CallError::not_attempted(
            "Verified Updates require a newer daemon",
        ));
    }
    Ok(())
}

fn require_topics(client: &Client) -> CallResult<()> {
    if client.has_capability(demi_protocol::topics::TOPICS_CAPABILITY) {
        Ok(())
    } else {
        Err(CallError::not_attempted(
            "This daemon does not support Project Desk discussions and updates",
        ))
    }
}

fn require_quiet_chat(client: &Client) -> CallResult<()> {
    if !client.has_capability(chat::CAPABILITY) {
        return Err(CallError::not_attempted(
            "This daemon does not support durable Quiet Chat state",
        ));
    }
    Ok(())
}

/// Use positive evidence from the RPC boundary. Neither error text nor
/// a generic daemon refusal tells us whether the actor ran the command.
pub(super) fn operation_error(error: CallError) -> OperationError {
    match error.no_effect() {
        Some(NoEffect::NotAttempted) => OperationError::NotAttempted(error.into()),
        Some(NoEffect::Refused) => OperationError::Refused(error.into()),
        None => OperationError::Unconfirmed(error.into()),
    }
}

/// One-shot calls have no command-worker state or shared connection.
struct TuiReceiptTransport(Paths);

impl TuiReceiptTransport {
    fn attachment_client(&self, expected: Option<&str>) -> OperationResult<Client> {
        let client = Client::connect_tui_existing(&self.0).map_err(OperationError::NotAttempted)?;
        let generation = client.attachment_generation().ok_or_else(|| {
            OperationError::NotAttempted("Attachments unavailable on this daemon".into())
        })?;
        if expected.is_some_and(|expected| expected != generation) {
            return Err(OperationError::NotAttempted(
                "Attachment draft expired; import the files again".into(),
            ));
        }
        Ok(client)
    }

    fn project_attachment_client(&self, draft: &AttachmentDraft) -> OperationResult<Client> {
        let client = self.attachment_client(Some(&draft.cache_generation))?;
        if !client.has_capability(PROJECT_CAPABILITY) {
            return Err(OperationError::NotAttempted(
                "This daemon does not support files in New project".into(),
            ));
        }
        Ok(client)
    }

    fn connect(&self) -> OperationResult<Client> {
        Client::connect_tui(&self.0).map_err(OperationError::NotAttempted)
    }
}

impl demi_tui::ReceiptTransport for TuiReceiptTransport {
    fn attachment_begin(&self, p: AttachmentBeginParams) -> OperationResult<AttachmentBatch> {
        let mut client = self.attachment_client(Some(&p.draft.cache_generation))?;
        client
            .request(method::ATTACHMENTS_BEGIN, &p, "decode attachment batch")
            .map_err(operation_error)
    }
    fn project_attachment_begin(
        &self,
        p: ProjectAttachmentBeginParams,
    ) -> OperationResult<AttachmentBatch> {
        self.project_attachment_client(&p.draft)?
            .request(
                method::ATTACHMENTS_BEGIN_PROJECT,
                &p,
                "decode project attachment batch",
            )
            .map_err(operation_error)
    }
    fn retain_project_attachments(
        &self,
        drafts: Vec<AttachmentDraft>,
    ) -> OperationResult<Vec<AttachmentDraft>> {
        let Some(first) = drafts.first() else {
            return Ok(Vec::new());
        };
        self.project_attachment_client(first)?
            .request(
                method::ATTACHMENTS_RETAIN_PROJECTS,
                &drafts,
                "decode expired project drafts",
            )
            .map_err(operation_error)
    }
    fn attachment_write(&self, p: AttachmentWriteParams) -> OperationResult<()> {
        let mut client = self.attachment_client(None)?;
        client
            .request::<_, Empty>(method::ATTACHMENTS_WRITE, &p, "decode attachment write")
            .map(|_| ())
            .map_err(operation_error)
    }
    fn attachment_commit(&self, p: AttachmentBatch) -> OperationResult<Vec<AttachmentRef>> {
        let mut client = self.attachment_client(None)?;
        client
            .request(method::ATTACHMENTS_COMMIT, &p, "decode attachment commit")
            .map_err(operation_error)
    }
    fn attachment_cancel(&self, p: AttachmentBatch) -> OperationResult<()> {
        let mut client = self.attachment_client(None)?;
        client
            .request::<_, Empty>(method::ATTACHMENTS_CANCEL, &p, "decode attachment cancel")
            .map(|_| ())
            .map_err(operation_error)
    }
    fn send_with_attachments(&self, p: AttachmentSendParams) -> OperationResult<Disposition> {
        let mut client = self.attachment_client(Some(&p.draft.cache_generation))?;
        client
            .request(method::ATTACHMENTS_SEND, &p, "decode attachment send")
            .map_err(operation_error)
    }
    fn project_create(&self, params: ProjectCreateParams) -> OperationResult<ProjectCreated> {
        let mut client = match &params.files {
            Some(files) => self.project_attachment_client(&files.draft)?,
            None => self.connect()?,
        };
        require_lightweight_projects(&client, &self.0).map_err(operation_error)?;
        if params.model.is_some() || params.thinking.is_some() {
            require_project_launch_options(&client, &self.0).map_err(operation_error)?;
        }
        if params.repository.is_some() {
            require_project_repository(&client, &self.0).map_err(operation_error)?;
        }
        if params.mcp.is_some() {
            require_project_mcp(&client, &self.0).map_err(operation_error)?;
        }
        client
            .request(
                method::PROJECT_CREATE,
                &params,
                "decode project creation receipt",
            )
            .map_err(operation_error)
    }

    fn topic_send(
        &self,
        params: demi_protocol::topics::TopicSendParams,
    ) -> OperationResult<Disposition> {
        let mut client = self.connect()?;
        require_topics(&client).map_err(operation_error)?;
        if params.conversation_generation.is_some() {
            require_director_fresh(&client, &self.0).map_err(operation_error)?;
        }
        client
            .request(
                demi_protocol::daemon::method::PROJECT_TOPIC_SEND,
                &params,
                "decode discussion send receipt",
            )
            .map_err(operation_error)
    }

    fn director_topic_send(
        &self,
        params: demi_protocol::topics::DirectorTopicSendParams,
    ) -> OperationResult<Disposition> {
        let mut client = self.connect()?;
        require_director_topics(&client).map_err(operation_error)?;
        if params.conversation_generation.is_some() {
            require_director_fresh(&client, &self.0).map_err(operation_error)?;
        }
        client
            .request(
                demi_protocol::daemon::method::DIRECTOR_TOPIC_SEND,
                &params,
                "decode director topic send receipt",
            )
            .map_err(operation_error)
    }

    fn send(&self, id: AgentId, text: String, mode: SendMode) -> OperationResult<Disposition> {
        let mut client = self.connect()?;
        client.send(id, text, mode).map_err(operation_error)
    }

    fn send_with_fences(
        &self,
        id: AgentId,
        text: String,
        mode: SendMode,
        authority: Option<AuthorityFence>,
        conversation_generation: Option<u32>,
        live_handoff: bool,
    ) -> OperationResult<Disposition> {
        if live_handoff && authority.is_none() {
            return Err(OperationError::NotAttempted(
                "Shared project replies require a current authority fence".into(),
            ));
        }
        if authority.is_none() && conversation_generation.is_none() {
            return self.send(id, text, mode);
        }
        let mut client = self.connect()?;
        if live_handoff {
            require_live_handoff(&client, &self.0).map_err(operation_error)?;
        } else if authority.is_some() {
            require_owner_authority(&client, &self.0).map_err(operation_error)?;
        }
        if conversation_generation.is_some() {
            require_director_fresh(&client, &self.0).map_err(operation_error)?;
        }
        client
            .request(
                method::AGENTS_SEND,
                &AuthorityParams {
                    target: SendParams {
                        conversation_generation,
                        id,
                        text,
                        mode,
                        origin: None,
                    },
                    authority,
                },
                "decode fenced send result",
            )
            .map_err(operation_error)
    }

    fn reply_handoff(&self, params: HandoffReplyParams) -> OperationResult<Disposition> {
        let mut client = self.connect()?;
        require_owner_authority(&client, &self.0).map_err(operation_error)?;
        client
            .request(
                method::PROJECT_REPLY_HANDOFF,
                &params,
                "decode handoff reply receipt",
            )
            .map_err(operation_error)
    }

    fn dismiss_handoff(&self, target: HandoffTarget) -> OperationResult<()> {
        let mut client = self.connect()?;
        require_owner_authority(&client, &self.0).map_err(operation_error)?;
        client
            .request(
                method::PROJECT_DISMISS_HANDOFF,
                &target,
                "decode handoff dismissal",
            )
            .map_err(operation_error)
    }

    fn project_take_quiet(&self, params: TakeParams) -> OperationResult<TransferReceipt> {
        let mut client = self.connect()?;
        require_quiet_take(&client, &self.0).map_err(operation_error)?;
        client
            .request(
                method::PROJECT_TAKE_QUIET,
                &params,
                "decode takeover receipt",
            )
            .map_err(operation_error)
    }

    fn project_take_archive(&self, params: TakeArchiveParams) -> OperationResult<TransferReceipt> {
        let mut client = self.connect()?;
        require_live_handoff(&client, &self.0).map_err(operation_error)?;
        client
            .request(
                method::PROJECT_TAKE_ARCHIVE,
                &params,
                "decode archive and takeover receipt",
            )
            .map_err(operation_error)
    }

    fn project_handback_quiet(
        &self,
        params: HandbackQuietParams,
    ) -> OperationResult<TransferReceipt> {
        let mut client = self.connect()?;
        require_quiet_handback(&client, &self.0).map_err(operation_error)?;
        client
            .request(
                method::PROJECT_HANDBACK_QUIET,
                &params,
                "decode quiet handback receipt",
            )
            .map_err(operation_error)
    }

    fn project_handback_live(
        &self,
        params: HandbackQuietParams,
    ) -> OperationResult<TransferReceipt> {
        let mut client = self.connect()?;
        require_live_handoff(&client, &self.0).map_err(operation_error)?;
        client
            .request(
                method::PROJECT_HANDBACK_LIVE,
                &params,
                "decode live handback receipt",
            )
            .map_err(operation_error)
    }

    fn compact(
        &self,
        id: AgentId,
        instructions: Option<String>,
        conversation_generation: Option<u32>,
    ) -> OperationResult<CompactResult> {
        let mut client = self.connect()?;
        client
            .compact(id, instructions, conversation_generation)
            .map_err(operation_error)
    }

    fn tree_target(
        &self,
        operation: TreeOperation,
        id: AgentId,
        conversation_generation: u32,
    ) -> OperationResult<TreeReceipt> {
        let mut client = self.connect()?;
        let capability = match operation {
            TreeOperation::Park | TreeOperation::Unpark => TREE_PARK_CAPABILITY,
            _ => TREE_ELIGIBILITY_CAPABILITY,
        };
        if !client.has_capability(capability) {
            return Err(OperationError::NotAttempted(
                "Tree operations unavailable on this daemon".into(),
            ));
        }
        fn guarded<T>(target: T) -> EligibleParams<T> {
            EligibleParams {
                target,
                require_eligible: true,
            }
        }
        let reply = match operation {
            TreeOperation::Resume => client
                .request::<_, ResumeResult>(
                    method::AGENTS_RESUME,
                    &guarded(ResumeParams {
                        id,
                        repair: false,
                        review_writer: false,
                        confirm_writer_stopped: None,
                    }),
                    "decode resume",
                )
                .map(|_| TreeReceipt::Applied),
            TreeOperation::Interrupt => client
                .request::<_, InterruptResult>(
                    method::AGENTS_INTERRUPT,
                    &guarded(InterruptParams {
                        id,
                        conversation_generation: Some(conversation_generation),
                    }),
                    "decode interrupt",
                )
                .map(TreeReceipt::InterruptRequested),
            TreeOperation::Compact => client
                .request::<_, CompactResult>(
                    method::AGENTS_COMPACT,
                    &guarded(CompactParams {
                        id,
                        instructions: None,
                        conversation_generation: Some(conversation_generation),
                    }),
                    "decode compact result",
                )
                .map(|_| TreeReceipt::Applied),
            TreeOperation::Park => client
                .request::<_, Empty>(
                    method::AGENTS_PARK_IDLE,
                    &IdParams { id },
                    "decode idle park",
                )
                .map(|_| TreeReceipt::Applied),
            TreeOperation::Unpark => client
                .request::<_, UnparkResult>(
                    method::AGENTS_UNPARK,
                    &IdParams { id },
                    "decode unpark",
                )
                .map(|result| match result {
                    UnparkResult::Started => TreeReceipt::Applied,
                    UnparkResult::Queued => TreeReceipt::Queued,
                }),
        };
        match reply {
            Err(error) if error.code() == Some(RpcError::NOT_ELIGIBLE) => {
                Ok(TreeReceipt::Skipped(error.into()))
            }
            result => result.map_err(operation_error),
        }
    }
}

/// The push stream has its own connection, read on the TUI's reader thread.
struct Subscription(Client);

impl demi_tui::Subscription for Subscription {
    fn input_reporter(&mut self) -> Option<demi_tui::InputReporter> {
        self.0
            .has_capability(TUI_SETTLED_INPUT_CAPABILITY)
            .then(|| self.0.input_reporter())
            .flatten()
    }

    fn next(&mut self) -> Result<Notification> {
        let value = self.0.notification()?;
        serde_json::from_value(value).map_err(|e| {
            // The input writer also holds this socket. Invalidate the feed
            // immediately, without waiting for the UI to drain its close.
            self.0.close();
            format!("decode notification: {e}")
        })
    }
}

impl demi_tui::Host for TuiHost {
    fn desktop_alert_source(&self) -> Option<demi_tui::OpenAlertFeed> {
        inherited_agent_id(&self.paths)
            .is_none()
            .then(|| desktop_alerts::source(self.paths.clone()))
    }

    fn subscribe(
        &mut self,
        since: BTreeMap<AgentId, Cursor>,
    ) -> Result<Box<dyn demi_tui::Subscription>> {
        let mut client = Client::connect_tui(&self.paths)?;
        client.subscribe(SubscribeParams { ids: None, since })?;
        if let Some(mut old) = self.client.take() {
            old.close();
        }
        Ok(Box::new(Subscription(client)))
    }

    fn snapshot(&mut self) -> Result<demi_tui::Snapshot> {
        let primary = self.rpc(Client::director_ensure)?;
        let agents = self.rpc(Client::agents)?;
        let requests = self.rpc(|c| c.requests(RequestsListParams::default()))?;
        let client = self.client.as_ref().expect("RPC connected");
        Ok(demi_tui::Snapshot {
            agents,
            primary_director_id: Some(primary.id),
            requests,
            notification_settings: client.notification_settings(),
            project_authority_available: require_owner_authority(client, &self.paths).is_ok(),
            quiet_handback_available: require_quiet_handback(client, &self.paths).is_ok(),
            quiet_take_available: require_quiet_take(client, &self.paths).is_ok(),
            live_handoff_available: require_live_handoff(client, &self.paths).is_ok(),
            director_topics_available: require_director_topics(client).is_ok(),
            lightweight_projects_available: require_lightweight_projects(client, &self.paths)
                .is_ok(),
            project_launch_options_available: require_project_launch_options(client, &self.paths)
                .is_ok(),
            project_repository_available: require_project_repository(client, &self.paths).is_ok(),
            project_mcp_available: require_project_mcp(client, &self.paths).is_ok(),
            director_fresh_available: require_director_fresh(client, &self.paths).is_ok(),
            attachment_generation: client.attachment_generation().map(str::to_owned),
            project_attachments: client.has_capability(PROJECT_CAPABILITY)
                && client.attachment_generation().is_some(),
        })
    }

    fn project_authority(
        &mut self,
        params: ProjectAuthorityParams,
    ) -> Result<ProjectAuthorityResult> {
        let paths = self.paths.clone();
        self.rpc(|client| {
            require_owner_authority(client, &paths)?;
            client.request(
                method::PROJECT_AUTHORITY,
                &params,
                "decode project authority",
            )
        })
    }

    fn director_create(
        &mut self,
        name: String,
        repo_keys: Vec<String>,
    ) -> OperationResult<SpawnResult> {
        self.operation(|c| {
            c.director_create(DirectorCreateParams {
                name,
                task: None,
                repo_keys,
            })
        })
    }

    fn director_fresh(&mut self, params: FreshParams) -> OperationResult<FreshResult> {
        let paths = self.paths.clone();
        let result = self.operation(|c| {
            require_director_fresh(c, &paths)?;
            c.request(method::DIRECTOR_FRESH, &params, "decode fresh conversation")
        });
        if result.is_ok()
            && let Some(routes) = self.panel_routes.get_mut(&params.id)
        {
            // Retain reserved invocation names, not old live handles.
            for handle in routes.values_mut() {
                *handle = None;
            }
        }
        result
    }

    fn director_repos(&mut self) -> Result<Vec<demi_protocol::daemon::DirectorRepo>> {
        self.rpc(|client| {
            if !client.has_capability("director.repo-choices.v1") {
                return Err(CallError::message(
                    "Director repository choices unavailable",
                ));
            }
            client.request(
                demi_protocol::daemon::method::DIRECTOR_REPOS,
                &demi_protocol::daemon::Empty::default(),
                "decode director repository choices",
            )
        })
    }

    fn artifacts_list(&mut self) -> Result<ArtifactListResult> {
        self.rpc(|client| {
            if !client.has_capability("artifacts.v1") {
                return Err(CallError::message(
                    "Artifacts are not supported by this daemon",
                ));
            }
            client.request(
                demi_protocol::daemon::method::ARTIFACTS_LIST,
                &ArtifactListParams::default(),
                "decode artifacts list",
            )
        })
    }

    fn artifact_unpublish(
        &mut self,
        params: ArtifactUnpublishParams,
    ) -> OperationResult<ArtifactUnpublishResult> {
        self.operation(|client| {
            if !client.has_capability(ARTIFACT_UNPUBLISH_CAPABILITY) {
                return Err(CallError::not_attempted(
                    "Guarded Unpublish is not supported by this daemon",
                ));
            }
            client.request(
                method::ARTIFACTS_UNPUBLISH,
                &params,
                "decode Unpublish receipt",
            )
        })
    }

    fn board_read(&mut self, request: BoardRead) -> Result<BoardReadResult> {
        self.rpc(|client| {
            let capability = match &request {
                BoardRead::Threads(_) | BoardRead::Thread(_) => "boards.v1",
                BoardRead::Repos | BoardRead::RepoThreads(_) | BoardRead::RepoThread(_) => {
                    "boards.repo.v1"
                }
            };
            if !client.has_capability(capability) {
                return Err(CallError::message(format!(
                    "Boards unavailable (daemon does not advertise {capability})"
                )));
            }
            client.board_read(request)
        })
    }

    fn desk_read(&mut self, request: demi_tui::DeskRead) -> Result<demi_tui::DeskReadResult> {
        use demi_protocol::daemon::method::*;
        use demi_tui::{DeskRead as Q, DeskReadResult as R};
        let paths = self.paths.clone();
        self.rpc(|c| {
            if let Q::ProjectLaunchOptions { params, .. } = request {
                require_project_launch_options(c, &paths)?;
                return c
                    .request(
                        PROJECT_LAUNCH_OPTIONS,
                        &params,
                        "decode project launch options",
                    )
                    .map(R::ProjectLaunchOptions);
            }
            if let Q::ProjectMcpCatalog { params, .. } = request {
                require_project_mcp(c, &paths)?;
                return c
                    .request(PROJECT_MCP_CATALOG, &params, "decode project MCP catalog")
                    .map(R::ProjectMcpCatalog);
            }
            if let Q::ProjectCreateStatus(params) = request {
                require_lightweight_projects(c, &paths)?;
                return c
                    .request(
                        PROJECT_CREATE_STATUS,
                        &params,
                        "decode project creation status",
                    )
                    .map(R::ProjectCreateStatus);
            }
            if let Q::HeldRecoveryStatus { params, .. } = request {
                require_owner_authority(c, &paths)?;
                return c
                    .request(
                        PROJECT_RECOVER_HELD_STATUS,
                        &params,
                        "decode held recovery status",
                    )
                    .map(R::HeldRecoveryStatus);
            }
            require_topics(c)?;
            if matches!(request, Q::Updates(_) | Q::Excerpt { .. }) {
                require_reports(c)?;
            }
            match request {
                Q::Updates(params) => c
                    .request(
                        PROJECT_UPDATE_CHECKPOINTS,
                        &params,
                        "decode project updates",
                    )
                    .map(R::Updates),
                Q::Excerpt { params, id } => c
                    .request(
                        PROJECT_REPORT,
                        &demi_protocol::topics::AckUpdatesParams {
                            director_id: params.root_id,
                            observed: vec![demi_protocol::topics::ObservedUpdate {
                                lead_id: params.lead_id,
                                delivery_id: id,
                            }],
                        },
                        "decode exact project report",
                    )
                    .map(R::Excerpt),
                Q::Topics(scope) => c
                    .request(PROJECT_TOPICS, &scope, "decode project discussions")
                    .map(R::Topics),
                Q::History(params) => c
                    .request(PROJECT_TOPIC_HISTORY, &params, "decode discussion history")
                    .map(R::History),
                Q::DirectorTopics(params) => {
                    require_director_topics(c)?;
                    c.request(DIRECTOR_TOPICS, &params, "decode director topics")
                        .map(R::DirectorTopics)
                }
                Q::DirectorHistory(params) => {
                    require_director_topics(c)?;
                    c.request(
                        DIRECTOR_TOPIC_HISTORY,
                        &params,
                        "decode director topic history",
                    )
                    .map(R::History)
                }
                Q::ProjectLaunchOptions { .. }
                | Q::ProjectMcpCatalog { .. }
                | Q::ProjectCreateStatus(_)
                | Q::HeldRecoveryStatus { .. } => unreachable!(),
            }
        })
    }

    fn desk_write(
        &mut self,
        request: demi_tui::DeskWrite,
    ) -> OperationResult<demi_tui::DeskWriteResult> {
        use demi_protocol::daemon::method::*;
        use demi_tui::{DeskWrite as Q, DeskWriteResult as R};
        let paths = self.paths.clone();
        self.operation(|c| {
            if let Q::RenameProject(params) = request {
                require_lightweight_projects(c, &paths)?;
                return c
                    .request(PROJECT_RENAME, &params, "decode project rename receipt")
                    .map(R::ProjectRenamed);
            }
            require_topics(c)?;
            match request {
                Q::Acknowledge(params) => {
                    require_reports(c)?;
                    c.request(PROJECT_ACK_UPDATES, &params, "decode checkpoint receipt")
                        .map(R::Acknowledged)
                }
                Q::Create(params) => c
                    .request(
                        PROJECT_TOPIC_CREATE,
                        &params,
                        "decode discussion creation receipt",
                    )
                    .map(R::Created),
                Q::RenameTopic(params) => {
                    require_director_topics(c)?;
                    c.request(
                        DIRECTOR_TOPIC_RENAME,
                        &params,
                        "decode topic rename receipt",
                    )
                    .map(R::DirectorTopic)
                }
                Q::RenameProject(_) => unreachable!(),
            }
        })
    }

    fn chat_state(&mut self, params: ChatStateParams) -> Result<ChatState> {
        self.rpc(|c| {
            require_quiet_chat(c)?;
            c.request(
                demi_protocol::daemon::method::CHAT_STATE,
                &params,
                "decode chat state",
            )
        })
    }

    fn chat_state_v2(
        &mut self,
        params: ChatStateParams,
    ) -> Result<demi_protocol::chat::ChatStateV2> {
        self.rpc(|c| {
            require_quiet_chat(c)?;
            if require_director_topics(c).is_ok() {
                c.request(
                    method::CHAT_STATE_V2,
                    &params,
                    "decode chat state with director topics",
                )
            } else {
                c.request::<_, ChatState>(method::CHAT_STATE, &params, "decode legacy chat state")
                    .map(Into::into)
            }
        })
    }

    fn set_chat_block_seen(&mut self, params: SetChatBlockSeenParams) -> OperationResult<()> {
        self.operation(|c| {
            require_quiet_chat(c)?;
            c.request::<_, demi_protocol::daemon::Empty>(
                demi_protocol::daemon::method::CHAT_SET_BLOCK_SEEN,
                &params,
                "decode message fold state",
            )
            .map(drop)
        })
    }

    fn set_chat_presentation(&mut self, params: SetChatPresentationParams) -> OperationResult<()> {
        self.operation(|c| {
            require_quiet_chat(c)?;
            c.request::<_, demi_protocol::daemon::Empty>(
                demi_protocol::daemon::method::CHAT_SET_PRESENTATION,
                &params,
                "decode chat presentation",
            )
            .map(drop)
        })
    }

    fn transcript(
        &mut self,
        id: &AgentId,
        before: Option<TranscriptPosition>,
    ) -> Result<TranscriptPage> {
        self.rpc(|c| c.transcript(id.clone(), before, None))
    }

    fn receipt_transport(&self) -> impl demi_tui::ReceiptTransport {
        TuiReceiptTransport(self.paths.clone())
    }

    fn interrupt(
        &mut self,
        id: &AgentId,
        conversation_generation: u32,
    ) -> OperationResult<InterruptResult> {
        self.operation(|c| c.interrupt(id, Some(conversation_generation)))
    }

    fn recover_held(
        &mut self,
        params: ProjectRecoverHeldParams,
    ) -> OperationResult<InterruptResult> {
        let paths = self.paths.clone();
        self.operation(|client| {
            require_owner_authority(client, &paths)?;
            client.request(
                method::PROJECT_RECOVER_HELD,
                &params,
                "decode held recovery receipt",
            )
        })
    }

    fn dequeue(&mut self, id: &AgentId) -> OperationResult<InterruptResult> {
        self.operation(|c| c.dequeue(id))
    }

    fn stop(
        &mut self,
        id: &AgentId,
        mode: StopMode,
        conversation_generation: u32,
    ) -> OperationResult<Lifecycle> {
        self.operation(|c| c.stop(id.clone(), mode, Some(conversation_generation)))?;
        self.rpc(|c| c.agent(id))
            .map(|r| r.row.lifecycle)
            .map_err(|error| {
                OperationError::Unconfirmed(format!(
                    "Stop acknowledged; lifecycle check failed: {error}"
                ))
            })
    }

    fn resume(
        &mut self,
        id: &AgentId,
        repair: bool,
        confirm_writer_stopped: Option<WriterReview>,
    ) -> OperationResult<ResumeResult> {
        self.operation(|c| c.resume(id, repair, confirm_writer_stopped))
    }

    fn remove(
        &mut self,
        id: &AgentId,
        workspace: RemoveWorkspace,
    ) -> OperationResult<RemoveResult> {
        self.operation(|c| c.remove(id.clone(), workspace))
    }

    fn respond(&mut self, id: &RequestId, response: InteractionResponse) -> OperationResult<()> {
        self.operation(|c| c.respond(id.clone(), response))
            .map(drop)
    }

    fn respond_with_authority(
        &mut self,
        id: &RequestId,
        response: InteractionResponse,
        authority: Option<AuthorityFence>,
    ) -> OperationResult<()> {
        if authority.is_none() {
            return self.respond(id, response);
        }
        let paths = self.paths.clone();
        self.operation(|client| {
            require_owner_authority(client, &paths)?;
            let params = AuthorityParams {
                target: RespondParams {
                    request_id: id.clone(),
                    response,
                },
                authority,
            };
            client
                .request::<_, Empty>(
                    method::REQUESTS_RESPOND,
                    &params,
                    "decode fenced request response",
                )
                .map(drop)
        })
    }

    fn commands(&mut self, id: &AgentId) -> Result<Vec<AgentCommand>> {
        use demi_protocol::control::{CommandAction, CommandSource};
        let (mut commands, routes) = self.rpc(|c| {
            let commands = c.commands(id)?;
            let routes = if c.has_capability(demi_protocol::panel::CAPABILITY) {
                match c.panel(&PanelCall {
                    agent_id: id.clone(),
                    op: PanelOp::Catalog,
                })? {
                    PanelReply::Catalog { routes } => routes,
                    _ => {
                        return Err(CallError::message(
                            "Native catalogue unavailable; no slash command sent",
                        ));
                    }
                }
            } else {
                Vec::new()
            };
            Ok((commands, routes))
        })?;
        let known = self.panel_routes.entry(id.clone()).or_default();
        // `/mcp` is a native control even before a writer has advertised a
        // route. A missing panel (or a same-name Pi command) must never turn
        // this spelling into an ordinary Send.
        known.entry("mcp".into()).or_insert(None);
        for handle in known.values_mut() {
            *handle = None;
        }
        for r in routes {
            // The daemon already proved this name belonged to a native route.
            // A fresh owner must retain it even if Pi now reports a built-in
            // with that spelling. Only a live, matching extension can open.
            let bound = AgentCommand::unique_extension(&commands, &r.invocation);
            known.insert(r.invocation, r.route.filter(|_| bound));
        }
        // Remember previously reserved invocations even across socket changes.
        for (name, route) in known {
            let description = Some(
                if route.is_some() {
                    "Open native panel"
                } else {
                    "Native panel unavailable; requires Pi's TUI if Attach is available"
                }
                .into(),
            );
            if let Some(command) = commands.iter_mut().find(|c| c.name == *name) {
                command.action = CommandAction::NativePanel;
                command.description = description;
            } else {
                commands.push(AgentCommand {
                    name: name.clone(),
                    source: CommandSource::Extension,
                    action: CommandAction::NativePanel,
                    description,
                });
            }
        }
        Ok(commands)
    }

    fn panel_disconnect(&self) -> Option<Box<dyn FnOnce() + Send>> {
        self.client.as_ref()?.disconnect_handle()
    }
    fn open_panel(&mut self, id: &AgentId, name: &str) -> Result<PanelReply> {
        let Some(route) = self
            .panel_routes
            .get(id)
            .and_then(|routes| routes.get(name))
            .cloned()
            .flatten()
        else {
            return Ok(PanelReply::Refused {
                reason: demi_protocol::panel::PanelRefusal::Unavailable,
            });
        };
        self.panel(PanelCall {
            agent_id: id.clone(),
            op: PanelOp::Open { route },
        })
    }
    fn panel(&mut self, call: PanelCall) -> Result<PanelReply> {
        self.rpc(|c| c.panel(&call))
    }

    fn configure(
        &mut self,
        id: &AgentId,
        model: Option<String>,
        thinking: Option<String>,
        conversation_generation: Option<u32>,
    ) -> OperationResult<ConfigureResult> {
        self.operation(|c| c.configure(id.clone(), model, thinking, conversation_generation))
    }

    fn models(&mut self, id: &AgentId) -> Result<ModelsResult> {
        self.rpc(|c| c.models(id))
    }

    fn scoped_models(&mut self, id: &AgentId) -> Result<ModelsResult> {
        let scope = self.rpc(|c| c.scoped_models(id))?;
        Ok(ModelsResult {
            models: scope.models,
            current_model: scope.current_model,
            ..ModelsResult::default()
        })
    }

    fn control(
        &mut self,
        id: &AgentId,
        action: AgentControl,
        conversation_generation: Option<u32>,
    ) -> OperationResult<AgentControlResult> {
        self.operation(|c| {
            c.control(AgentControlParams {
                id: id.clone(),
                action,
                conversation_generation,
            })
        })
    }

    fn action(&mut self, action: demi_tui::HostAction) -> Result<Box<dyn demi_tui::ActionJob>> {
        Ok(match action {
            demi_tui::HostAction::Attach(id) => {
                Box::new(attach::TuiAttach::new(self.paths.clone(), id))
            }
            demi_tui::HostAction::Review(id, workspace) => {
                self.review.job(self.paths.clone(), id, workspace)
            }
        })
    }
}
