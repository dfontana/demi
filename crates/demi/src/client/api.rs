//! Typed daemon operations shared by the CLI and the TUI host. Transport,
//! deadlines and refusal strings remain in the blocking client.

use demi_protocol::agent::{AgentRow, SpawnSpec};
use demi_protocol::artifact::{
    ArtifactListParams, ArtifactListResult, ArtifactRemoveParams, ArtifactRemoveResult,
};
use demi_protocol::attach::{AttachBeginParams, AttachEndParams, AttachStatus};
use demi_protocol::authority::{AUTHORITY_CAPABILITY, AuthorityFence, AuthorityParams};
use demi_protocol::cache::{CacheListResult, CachePruneParams, CachePruneResult};
use demi_protocol::control::{
    AgentCommand, AgentControlParams, AgentControlResult, CompactParams, CompactResult,
    ConfigureParams, ConfigureResult, ModelsResult,
};
use demi_protocol::daemon::{
    AgentDetail, DaemonStatus, DirectorCreateParams, Disposition, Empty, IdParams, InterruptParams,
    InterruptResult, RequestsListParams, ResolveParams, RespondParams, ResumeResult, SendMode,
    SendParams, SpawnResult, StopMode, StopParams, SubscribeParams, WRITER_REVIEW_CAPABILITY,
    WriterReview, method,
};
use demi_protocol::history::{
    RemoveParams, RemoveResult, RemoveWorkspace, TranscriptPage, TranscriptParams,
    TranscriptPosition,
};
use demi_protocol::ids::RequestId;
use demi_protocol::interaction::{InteractionRequest, InteractionResponse};
use demi_tui::{BoardRead, BoardReadResult};
use serde::{Serialize, de::DeserializeOwned};

use super::{AgentId, CallError, CallResult, Client, Value};

impl Client {
    pub(crate) fn request<P: Serialize, R: DeserializeOwned>(
        &mut self,
        method: &str,
        params: &P,
        label: &str,
    ) -> CallResult<R> {
        let params = serde_json::to_value(params)
            .map_err(|error| CallError::not_attempted(format!("encode {method}: {error}")))?;
        let reply = self.call(method, params)?;
        serde_json::from_value(reply)
            .map_err(|error| CallError::message(format!("{label}: {error}")))
    }

    fn by_id<R: DeserializeOwned>(
        &mut self,
        method: &str,
        id: &AgentId,
        label: &str,
    ) -> CallResult<R> {
        self.request(method, &IdParams { id: id.clone() }, label)
    }

    pub(crate) fn artifacts_list(
        &mut self,
        params: ArtifactListParams,
    ) -> CallResult<ArtifactListResult> {
        self.request(method::ARTIFACTS_LIST, &params, "decode artifact list")
    }

    pub(crate) fn artifacts_remove(
        &mut self,
        params: ArtifactRemoveParams,
    ) -> CallResult<ArtifactRemoveResult> {
        self.request(method::ARTIFACTS_REMOVE, &params, "decode artifact removal")
    }

    pub(crate) fn daemon_status(&mut self) -> CallResult<DaemonStatus> {
        self.request(
            method::DAEMON_STATUS,
            &Empty::default(),
            "decode daemon status",
        )
    }

    /// The reply body is ignored: a newer daemon may add fields to it.
    pub(crate) fn shutdown(&mut self) -> CallResult<()> {
        self.call(method::DAEMON_SHUTDOWN, Value::Object(Default::default()))
            .map(drop)
    }

    pub(crate) fn director_ensure(&mut self) -> CallResult<SpawnResult> {
        self.request(
            method::DIRECTOR_ENSURE,
            &Empty::default(),
            "decode director",
        )
    }

    pub(crate) fn director_new(&mut self) -> CallResult<SpawnResult> {
        self.request(method::DIRECTOR_NEW, &Empty::default(), "decode director")
    }

    pub(crate) fn director_create(
        &mut self,
        params: DirectorCreateParams,
    ) -> CallResult<SpawnResult> {
        if !self.has_capability("director.threads.v1") {
            return Err(CallError::not_attempted(
                "Director threads unavailable (daemon does not advertise director.threads.v1)",
            ));
        }
        self.request(method::DIRECTOR_CREATE, &params, "decode director")
    }

    pub(crate) fn agents(&mut self) -> CallResult<Vec<AgentRow>> {
        self.request(method::AGENTS_LIST, &Empty::default(), "decode agent rows")
    }

    /// The daemon's name-or-id-prefix resolution (`agents.resolve`).
    pub(crate) fn resolve(&mut self, agent: &str) -> CallResult<AgentRow> {
        self.request(
            method::AGENTS_RESOLVE,
            &ResolveParams {
                agent: agent.to_owned(),
            },
            "decode agent row",
        )
    }

    pub(crate) fn agent(&mut self, id: &AgentId) -> CallResult<AgentDetail> {
        self.by_id(method::AGENTS_GET, id, "decode agent")
    }

    pub(crate) fn interrupt(
        &mut self,
        id: &AgentId,
        conversation_generation: Option<u32>,
    ) -> CallResult<InterruptResult> {
        self.request(
            method::AGENTS_INTERRUPT,
            &InterruptParams {
                id: id.clone(),
                conversation_generation,
            },
            "decode interrupt",
        )
    }

    pub(crate) fn dequeue(&mut self, id: &AgentId) -> CallResult<InterruptResult> {
        self.by_id(method::AGENTS_DEQUEUE, id, "decode dequeue")
    }

    pub(crate) fn resume(
        &mut self,
        id: &AgentId,
        repair: bool,
        confirm_writer_stopped: Option<WriterReview>,
    ) -> CallResult<ResumeResult> {
        if confirm_writer_stopped.is_some() && !repair {
            return Err(CallError::not_attempted(
                "writer confirmation requires a targeted repair Resume",
            ));
        }
        if confirm_writer_stopped.is_some() && !self.has_capability(WRITER_REVIEW_CAPABILITY) {
            return Err(CallError::not_attempted(format!(
                "daemon does not advertise {WRITER_REVIEW_CAPABILITY}; refusing writer-stopped confirmation"
            )));
        }
        let review_writer = repair && self.has_capability(WRITER_REVIEW_CAPABILITY);
        self.request(
            method::AGENTS_RESUME,
            &demi_protocol::daemon::ResumeParams {
                id: id.clone(),
                repair,
                review_writer,
                confirm_writer_stopped,
            },
            "decode resume",
        )
    }

    pub(crate) fn panel(
        &mut self,
        call: &demi_protocol::panel::PanelCall,
    ) -> CallResult<demi_protocol::panel::PanelReply> {
        if !self.has_capability(demi_protocol::panel::CAPABILITY) {
            return Err(CallError::not_attempted("Native panels unavailable"));
        }
        let reply: demi_protocol::panel::PanelReply =
            self.request(method::PANEL_CALL, call, "decode panel response")?;
        if reply.valid() {
            Ok(reply)
        } else {
            Err(CallError::message("Invalid panel response"))
        }
    }

    pub(crate) fn commands(&mut self, id: &AgentId) -> CallResult<Vec<AgentCommand>> {
        self.by_id(method::AGENTS_COMMANDS, id, "decode slash commands")
    }

    pub(crate) fn models(&mut self, id: &AgentId) -> CallResult<ModelsResult> {
        self.by_id(method::AGENTS_MODELS, id, "decode models")
    }

    pub(crate) fn scoped_models(
        &mut self,
        id: &AgentId,
    ) -> CallResult<demi_protocol::control::ScopedModels> {
        self.by_id(method::AGENTS_SCOPED_MODELS, id, "decode scoped models")
    }

    pub(crate) fn attach_status(&mut self, id: &AgentId) -> CallResult<Option<AttachStatus>> {
        self.by_id(method::ATTACH_STATUS, id, "invalid attach.status response")
    }

    pub(crate) fn spawn(&mut self, params: SpawnSpec) -> CallResult<SpawnResult> {
        self.request(method::AGENTS_SPAWN, &params, "decode spawn result")
    }

    pub(crate) fn send(
        &mut self,
        id: AgentId,
        text: String,
        mode: SendMode,
    ) -> CallResult<Disposition> {
        let params = SendParams {
            conversation_generation: None,
            id,
            text,
            mode,
            origin: None,
        };
        self.request(method::AGENTS_SEND, &params, "decode send result")
    }

    /// Native CLI send with an optional fence from the exact resolved row.
    /// Older daemons receive the unchanged SendParams shape. A caller that
    /// already has a fence must never silently drop it on a legacy daemon.
    pub(crate) fn send_cli(
        &mut self,
        id: AgentId,
        text: String,
        mode: SendMode,
        authority: Option<AuthorityFence>,
    ) -> CallResult<Disposition> {
        let target = SendParams {
            conversation_generation: None,
            id,
            text,
            mode,
            origin: None,
        };
        if self.has_capability(AUTHORITY_CAPABILITY) {
            self.request(
                method::AGENTS_SEND,
                &AuthorityParams { target, authority },
                "decode send result",
            )
        } else if authority.is_some() {
            Err(CallError::not_attempted(
                "daemon does not advertise project authority fencing; refresh before sending",
            ))
        } else {
            self.request(method::AGENTS_SEND, &target, "decode send result")
        }
    }

    pub(crate) fn stop(
        &mut self,
        id: AgentId,
        mode: StopMode,
        conversation_generation: Option<u32>,
    ) -> CallResult<Empty> {
        let params = StopParams {
            id,
            mode,
            conversation_generation,
        };
        self.request(method::AGENTS_STOP, &params, "decode stop result")
    }

    pub(crate) fn remove(
        &mut self,
        id: AgentId,
        workspace: RemoveWorkspace,
    ) -> CallResult<RemoveResult> {
        let params = RemoveParams { id, workspace };
        self.request(method::AGENTS_REMOVE, &params, "decode remove result")
    }

    pub(crate) fn compact(
        &mut self,
        id: AgentId,
        instructions: Option<String>,
        conversation_generation: Option<u32>,
    ) -> CallResult<CompactResult> {
        let params = CompactParams {
            id,
            instructions,
            conversation_generation,
        };
        self.request(method::AGENTS_COMPACT, &params, "decode compact result")
    }

    pub(crate) fn configure(
        &mut self,
        id: AgentId,
        model: Option<String>,
        thinking: Option<String>,
        conversation_generation: Option<u32>,
    ) -> CallResult<ConfigureResult> {
        let params = ConfigureParams {
            id,
            model,
            thinking,
            conversation_generation,
        };
        self.request(method::AGENTS_CONFIGURE, &params, "decode configure result")
    }

    pub(crate) fn control(&mut self, params: AgentControlParams) -> CallResult<AgentControlResult> {
        self.request(method::AGENTS_CONTROL, &params, "decode session control")
    }

    pub(crate) fn transcript(
        &mut self,
        id: AgentId,
        before: Option<TranscriptPosition>,
        limit: Option<usize>,
    ) -> CallResult<TranscriptPage> {
        let params = TranscriptParams { id, before, limit };
        self.request(method::TRANSCRIPT_GET, &params, "decode transcript")
    }

    pub(crate) fn requests(
        &mut self,
        params: RequestsListParams,
    ) -> CallResult<Vec<InteractionRequest>> {
        self.request(method::REQUESTS_LIST, &params, "decode inbox")
    }

    pub(crate) fn respond(
        &mut self,
        request_id: RequestId,
        response: InteractionResponse,
    ) -> CallResult<Empty> {
        let params = RespondParams {
            request_id,
            response,
        };
        self.request(method::REQUESTS_RESPOND, &params, "decode response")
    }

    /// Native CLI Answer Once with a fence observed on the request's exact
    /// target row. The original TUI `respond` API remains unchanged.
    pub(crate) fn respond_cli(
        &mut self,
        request_id: RequestId,
        response: InteractionResponse,
        authority: Option<AuthorityFence>,
    ) -> CallResult<Empty> {
        let target = RespondParams {
            request_id,
            response,
        };
        if self.has_capability(AUTHORITY_CAPABILITY) {
            self.request(
                method::REQUESTS_RESPOND,
                &AuthorityParams { target, authority },
                "decode response",
            )
        } else if authority.is_some() {
            Err(CallError::not_attempted(
                "daemon does not advertise project authority fencing; refresh before answering",
            ))
        } else {
            self.request(method::REQUESTS_RESPOND, &target, "decode response")
        }
    }

    pub(crate) fn subscribe(&mut self, params: SubscribeParams) -> CallResult<Empty> {
        self.request(method::EVENTS_SUBSCRIBE, &params, "decode subscription")
    }

    pub(crate) fn board_read(&mut self, request: BoardRead) -> CallResult<BoardReadResult> {
        match request {
            BoardRead::Threads(params) => self
                .request(method::BOARDS_THREADS, &params, "decode board threads")
                .map(BoardReadResult::Threads),
            BoardRead::Thread(params) => self
                .request(method::BOARDS_THREAD, &params, "decode board thread")
                .map(|page| BoardReadResult::Thread(Box::new(page))),
            BoardRead::Repos => self
                .request(
                    method::BOARDS_REPOS,
                    &Empty::default(),
                    "decode repository boards",
                )
                .map(BoardReadResult::Repos),
            BoardRead::RepoThreads(params) => self
                .request(
                    method::BOARDS_REPO_THREADS,
                    &params,
                    "decode repository threads",
                )
                .map(BoardReadResult::RepoThreads),
            BoardRead::RepoThread(params) => self
                .request(
                    method::BOARDS_REPO_THREAD,
                    &params,
                    "decode repository thread",
                )
                .map(|page| BoardReadResult::RepoThread(Box::new(page))),
        }
    }

    pub(crate) fn cache_list(&mut self) -> CallResult<CacheListResult> {
        self.request(method::CACHE_LIST, &Empty::default(), "decode cache list")
    }

    pub(crate) fn cache_prune(&mut self, params: CachePruneParams) -> CallResult<CachePruneResult> {
        self.request(method::CACHE_PRUNE, &params, "decode cache prune")
    }

    pub(crate) fn attach_release(&mut self, id: &AgentId) -> CallResult<AttachStatus> {
        self.request(
            method::ATTACH_RELEASE,
            &IdParams { id: id.clone() },
            "invalid attach.release response",
        )
    }

    /// Keep the raw begin reply until its lease id has been saved: even an
    /// invalid command payload must be followed by attach.end. The reply may
    /// take a day; the transport never retries it (see LONG_REPLIES).
    pub(crate) fn attach_begin(&mut self, id: &AgentId, force: bool) -> CallResult<Value> {
        self.request(
            method::ATTACH_BEGIN,
            &AttachBeginParams {
                id: id.clone(),
                force,
            },
            "invalid attach.begin response",
        )
    }

    pub(crate) fn attach_end(&mut self, id: &AgentId, lease_id: &str) -> CallResult<AttachStatus> {
        self.request(
            method::ATTACH_END,
            &AttachEndParams {
                id: id.clone(),
                lease_id: lease_id.to_owned(),
            },
            "invalid attach.end response",
        )
    }
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixStream;
    use std::thread::{self, JoinHandle};

    use demi_protocol::acp::{CreateElicitationResponse, ElicitationAction};
    use demi_protocol::ids::RequestId;
    use serde_json::{Value, json};

    use super::*;

    fn fake_client(
        reply: std::result::Result<Value, Value>,
        authority_capability: bool,
    ) -> (Client, JoinHandle<Value>) {
        let (client_socket, mut server_socket) = UnixStream::pair().unwrap();
        let server_reader = server_socket.try_clone().unwrap();
        let server = thread::spawn(move || {
            let mut reader = BufReader::new(server_reader);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let request: Value = serde_json::from_str(&line).unwrap();
            let mut reply = match reply {
                Ok(result) => json!({"result": result}),
                Err(error) => json!({"error": error}),
            };
            reply["jsonrpc"] = json!("2.0");
            reply["id"] = request["id"].clone();
            server_socket
                .write_all(format!("{reply}\n").as_bytes())
                .unwrap();
            request
        });
        let mut client = Client::from_stream(client_socket, super::super::RpcTimeouts::default());
        if authority_capability {
            client.capabilities.push(AUTHORITY_CAPABILITY.to_owned());
        }
        (client, server)
    }

    #[test]
    fn cli_send_keeps_resolved_target_and_attaches_exact_authority_fence() {
        let (mut client, server) = fake_client(Ok(json!("sent")), true);
        assert_eq!(
            client
                .send_cli(
                    AgentId::from("worker-1"),
                    "hello".to_owned(),
                    SendMode::Auto,
                    Some(AuthorityFence {
                        lead_id: AgentId::from("lead-1"),
                        revision: 12,
                    }),
                )
                .unwrap(),
            Disposition::Sent
        );
        let request = server.join().unwrap();
        assert_eq!(request["method"], method::AGENTS_SEND);
        assert_eq!(request["params"]["id"], "worker-1");
        assert_eq!(
            request["params"]["authority"],
            json!({"leadId":"lead-1", "revision":12})
        );
        assert_eq!(request["params"]["text"], "hello");
        assert!(request["params"].get("origin").is_none());
    }

    #[test]
    fn cli_send_refuses_a_stale_fence_without_retrying_unfenced() {
        let (mut client, server) = fake_client(
            Err(
                json!({"code": -32001, "message": "project authority changed; refresh before acting"}),
            ),
            true,
        );
        let error = client
            .send_cli(
                AgentId::from("worker-1"),
                "hello".to_owned(),
                SendMode::Auto,
                Some(AuthorityFence {
                    lead_id: AgentId::from("lead-1"),
                    revision: 12,
                }),
            )
            .unwrap_err();
        assert!(error.to_string().contains("project authority changed"));
        let request = server.join().unwrap();
        assert_eq!(request["method"], method::AGENTS_SEND);
        assert_eq!(
            request["params"]["authority"],
            json!({"leadId":"lead-1", "revision":12})
        );
    }

    #[test]
    fn resume_review_round_trip_keeps_the_exact_writer_confirmation() {
        let (client_socket, mut server_socket) = UnixStream::pair().unwrap();
        let server_reader = server_socket.try_clone().unwrap();
        let server = thread::spawn(move || {
            let mut reader = BufReader::new(server_reader);
            let mut requests = Vec::new();
            for result in [
                json!({"writerReview":{"launch":7, "token":"opaque-review-token"}}),
                json!({}),
            ] {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let request: Value = serde_json::from_str(&line).unwrap();
                let reply = json!({
                    "jsonrpc":"2.0", "id":request["id"], "result":result
                });
                server_socket
                    .write_all(format!("{reply}\n").as_bytes())
                    .unwrap();
                requests.push(request);
            }
            requests
        });
        let mut client = Client::from_stream(client_socket, super::super::RpcTimeouts::default());
        client.capabilities.push(WRITER_REVIEW_CAPABILITY.into());

        let review = client
            .resume(&AgentId::from("worker-1"), true, None)
            .unwrap()
            .writer_review
            .unwrap();
        assert_eq!(review.launch, 7);
        assert_eq!(review.token, "opaque-review-token");
        let result = client
            .resume(&AgentId::from("worker-1"), true, Some(review.clone()))
            .unwrap();
        assert!(result.writer_review.is_none());

        let requests = server.join().unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0]["method"], method::AGENTS_RESUME);
        assert_eq!(requests[0]["params"]["id"], "worker-1");
        assert_eq!(requests[0]["params"]["repair"], true);
        assert_eq!(requests[0]["params"]["reviewWriter"], true);
        assert!(requests[0]["params"].get("confirmWriterStopped").is_none());
        assert_eq!(requests[1]["method"], method::AGENTS_RESUME);
        assert_eq!(requests[1]["params"]["reviewWriter"], true);
        assert_eq!(
            requests[1]["params"]["confirmWriterStopped"],
            json!({"launch":7, "token":"opaque-review-token"})
        );
    }

    #[test]
    fn legacy_daemon_keeps_normal_resume_but_never_accepts_writer_confirmation() {
        let (mut client, server) = fake_client(Ok(json!({})), false);
        client
            .resume(&AgentId::from("worker-1"), true, None)
            .unwrap();
        let request = server.join().unwrap();
        assert_eq!(request["method"], method::AGENTS_RESUME);
        assert_eq!(request["params"], json!({"id":"worker-1", "repair":true}));

        let (client_socket, server_socket) = UnixStream::pair().unwrap();
        let mut client = Client::from_stream(client_socket, super::super::RpcTimeouts::default());
        let error = client
            .resume(
                &AgentId::from("worker-1"),
                true,
                Some(WriterReview {
                    launch: 7,
                    token: "opaque-review-token".into(),
                }),
            )
            .unwrap_err();
        assert_eq!(client.next, 0, "confirmation must be refused before RPC");
        assert!(error.to_string().contains(WRITER_REVIEW_CAPABILITY));
        drop(server_socket);
    }

    #[test]
    fn cli_send_without_capability_uses_legacy_flat_params() {
        let (mut client, server) = fake_client(Ok(json!("sent")), false);
        client
            .send_cli(
                AgentId::from("worker-1"),
                "hello".to_owned(),
                SendMode::Auto,
                None,
            )
            .unwrap();
        let request = server.join().unwrap();
        assert_eq!(request["method"], method::AGENTS_SEND);
        assert_eq!(
            request["params"],
            json!({"id":"worker-1", "text":"hello", "mode":"auto"})
        );
    }

    #[test]
    fn cli_send_never_drops_a_supplied_fence_for_a_legacy_daemon() {
        let (client_socket, server_socket) = UnixStream::pair().unwrap();
        let mut client = Client::from_stream(client_socket, super::super::RpcTimeouts::default());
        let error = client
            .send_cli(
                AgentId::from("worker-1"),
                "hello".to_owned(),
                SendMode::Auto,
                Some(AuthorityFence {
                    lead_id: AgentId::from("lead-1"),
                    revision: 12,
                }),
            )
            .unwrap_err();
        assert_eq!(client.next, 0, "fenced send must not be downgraded");
        assert!(
            error
                .to_string()
                .contains("does not advertise project authority")
        );
        drop(server_socket);
    }

    #[test]
    fn cli_response_keeps_answer_once_request_and_attaches_observed_fence() {
        let (mut client, server) = fake_client(Ok(json!({})), true);
        let response = InteractionResponse::Elicitation(CreateElicitationResponse::new(
            ElicitationAction::Cancel,
        ));
        let expected_response = serde_json::to_value(&response).unwrap();
        client
            .respond_cli(
                RequestId::from("request-1"),
                response,
                Some(AuthorityFence {
                    lead_id: AgentId::from("lead-1"),
                    revision: 13,
                }),
            )
            .unwrap();
        let request = server.join().unwrap();
        assert_eq!(request["method"], method::REQUESTS_RESPOND);
        assert_eq!(request["params"]["requestId"], "request-1");
        assert_eq!(
            request["params"]["authority"],
            json!({"leadId":"lead-1", "revision":13})
        );
        assert_eq!(request["params"]["response"], expected_response);
    }

    #[test]
    fn cli_response_without_capability_keeps_legacy_flat_params() {
        let (mut client, server) = fake_client(Ok(json!({})), false);
        let response = InteractionResponse::Elicitation(CreateElicitationResponse::new(
            ElicitationAction::Cancel,
        ));
        let expected_response = serde_json::to_value(&response).unwrap();
        client
            .respond_cli(RequestId::from("request-1"), response, None)
            .unwrap();
        let request = server.join().unwrap();
        assert_eq!(request["method"], method::REQUESTS_RESPOND);
        assert_eq!(request["params"]["requestId"], "request-1");
        assert!(request["params"].get("authority").is_none());
        assert_eq!(request["params"]["response"], expected_response);
    }
}
