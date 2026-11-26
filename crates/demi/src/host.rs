//! TUI host: connection lifetime/reconnection, not a second RPC API.

use std::collections::BTreeMap;

use demi_daemon::paths::Paths;
use demi_daemon::util::Result;
use demi_protocol::agent::Lifecycle;
use demi_protocol::control::{
    AgentCommand, AgentControl, AgentControlParams, AgentControlResult, CompactParams,
    CompactResult, ConfigureParams, ConfigureResult, ModelsResult,
};
use demi_protocol::daemon::{
    DirectorCreateParams, Notification, RequestsListParams, RespondParams, SendMode, SendParams,
    SpawnResult, StopMode, StopParams, SubscribeParams, TuiPresenceParams,
};
use demi_protocol::history::{
    RemoveParams, RemoveResult, RemoveWorkspace, TranscriptPage, TranscriptParams,
    TranscriptPosition,
};
use demi_protocol::ids::{AgentId, Cursor, RequestId};
use demi_protocol::interaction::InteractionResponse;
use demi_protocol::review::{ReviewDetail, ReviewGetParams, ReviewSummary};

use crate::client::{CallError, CallResult};
use crate::{Client, attach};

#[cfg(test)]
mod tests;

pub(super) struct TuiHost {
    paths: Paths,
    client: Option<Client>,
    presence: Option<TuiPresenceParams>,
}

impl TuiHost {
    pub(super) fn new(paths: Paths) -> Self {
        Self {
            paths,
            client: None,
            presence: None,
        }
    }

    fn rpc<T>(&mut self, call: impl FnOnce(&mut Client) -> CallResult<T>) -> Result<T> {
        if self.client.is_none() {
            let mut client = Client::connect_tui(&self.paths)?;
            if let Some(presence) = &self.presence {
                client.presence(presence.clone())?;
            }
            self.client = Some(client);
        }
        let result = call(self.client.as_mut().expect("connected")).map_err(String::from);
        if result.is_err() {
            // The next call reconnects and says hello again; never replay the
            // failed operation, even when it might already have taken effect.
            self.client = None;
        }
        result
    }
}

/// The push stream has its own connection, read on the TUI's reader thread.
struct Subscription(Client);

impl demi_tui::Subscription for Subscription {
    fn next(&mut self) -> Result<Notification> {
        let value = self.0.notification()?;
        serde_json::from_value(value).map_err(|e| format!("decode notification: {e}"))
    }
}

impl demi_tui::Host for TuiHost {
    fn subscribe(
        &mut self,
        since: BTreeMap<AgentId, Cursor>,
    ) -> Result<Box<dyn demi_tui::Subscription>> {
        let mut client = Client::connect_tui(&self.paths)?;
        client.subscribe(SubscribeParams { ids: None, since })?;
        self.client = None;
        Ok(Box::new(Subscription(client)))
    }

    fn snapshot(&mut self) -> Result<demi_tui::Snapshot> {
        let primary = self.rpc(Client::director_ensure)?;
        let agents = self.rpc(Client::agents)?;
        let requests = self.rpc(|c| c.requests(RequestsListParams::default()))?;
        let notification_settings = self
            .client
            .as_ref()
            .expect("RPC connected")
            .notification_settings();
        Ok(demi_tui::Snapshot {
            agents,
            primary_director_id: Some(primary.id),
            requests,
            notification_settings,
        })
    }

    fn director_create(&mut self, name: String, repo_keys: Vec<String>) -> Result<SpawnResult> {
        self.rpc(|c| {
            c.director_create(DirectorCreateParams {
                name,
                task: None,
                repo_keys,
            })
        })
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

    fn review_list(&mut self) -> Result<Vec<ReviewSummary>> {
        self.rpc(Client::review_list)
            .map_err(|error| error.to_string())
    }

    fn review_get(&mut self, params: ReviewGetParams) -> Result<ReviewDetail> {
        self.rpc(|client| client.review_get(params))
            .map_err(|error| error.to_string())
    }

    fn board_read(&mut self, request: demi_tui::BoardRead) -> Result<demi_tui::BoardReadResult> {
        self.rpc(|client| {
            use demi_protocol::daemon::{Empty, method};
            use demi_tui::{BoardRead, BoardReadResult};
            let capability = match &request {
                BoardRead::Threads(_) | BoardRead::Thread(_) => "boards.v1",
                _ => "boards.repo.v1",
            };
            if !client.has_capability(capability) {
                return Err(CallError::message(format!(
                    "Boards unavailable (daemon does not advertise {capability})"
                )));
            }
            match request {
                demi_tui::BoardRead::Threads(params) => client
                    .boards_threads(params)
                    .map(demi_tui::BoardReadResult::Threads),
                demi_tui::BoardRead::Thread(params) => client
                    .boards_thread(params)
                    .map(|page| BoardReadResult::Thread(Box::new(page))),
                BoardRead::Repos => client
                    .request(
                        method::BOARDS_REPOS,
                        &Empty::default(),
                        "decode repository boards",
                    )
                    .map(BoardReadResult::Repos),
                BoardRead::RepoThreads(params) => client
                    .request(
                        method::BOARDS_REPO_THREADS,
                        &params,
                        "decode repository threads",
                    )
                    .map(BoardReadResult::RepoThreads),
                BoardRead::RepoThread(params) => client
                    .request(
                        method::BOARDS_REPO_THREAD,
                        &params,
                        "decode repository thread",
                    )
                    .map(|page| BoardReadResult::RepoThread(Box::new(page))),
            }
        })
    }

    fn transcript(
        &mut self,
        id: &AgentId,
        before: Option<TranscriptPosition>,
    ) -> Result<TranscriptPage> {
        self.rpc(|c| {
            c.transcript(TranscriptParams {
                id: id.clone(),
                before,
                limit: None,
            })
        })
    }

    fn send(&mut self, id: &AgentId, text: String, mode: SendMode) -> Result<()> {
        self.rpc(|c| {
            c.send(SendParams {
                id: id.clone(),
                text,
                mode,
                origin: None,
            })
        })
        .map(drop)
    }

    fn interrupt(&mut self, id: &AgentId) -> Result<Vec<String>> {
        self.rpc(|c| c.interrupt(id)).map(|r| r.cleared)
    }

    fn dequeue(&mut self, id: &AgentId) -> Result<Vec<String>> {
        self.rpc(|c| c.dequeue(id)).map(|r| r.cleared)
    }

    fn stop(&mut self, id: &AgentId, mode: StopMode) -> Result<Lifecycle> {
        self.rpc(|c| {
            c.stop(StopParams {
                id: id.clone(),
                mode,
            })
        })?;
        self.rpc(|c| c.agent(id)).map(|r| r.row.lifecycle)
    }

    fn resume(&mut self, id: &AgentId) -> Result<()> {
        self.rpc(|c| c.resume(id)).map(drop)
    }

    fn remove(&mut self, id: &AgentId, workspace: RemoveWorkspace) -> Result<RemoveResult> {
        self.rpc(|c| {
            c.remove(RemoveParams {
                id: id.clone(),
                workspace,
            })
        })
    }

    fn respond(&mut self, id: &RequestId, response: InteractionResponse) -> Result<()> {
        self.rpc(|c| {
            c.respond(RespondParams {
                request_id: id.clone(),
                response,
            })
        })
        .map(drop)
    }

    fn commands(&mut self, id: &AgentId) -> Result<Vec<AgentCommand>> {
        self.rpc(|c| c.commands(id))
    }

    fn compact(&mut self, id: &AgentId, instructions: Option<String>) -> Result<CompactResult> {
        self.rpc(|c| {
            c.compact(CompactParams {
                id: id.clone(),
                instructions,
            })
        })
    }

    fn configure(
        &mut self,
        id: &AgentId,
        model: Option<String>,
        thinking: Option<String>,
    ) -> Result<ConfigureResult> {
        self.rpc(|c| {
            c.configure(ConfigureParams {
                id: id.clone(),
                model,
                thinking,
            })
        })
    }

    fn models(&mut self, id: &AgentId) -> Result<ModelsResult> {
        self.rpc(|c| c.models(id))
    }

    fn control(&mut self, id: &AgentId, action: AgentControl) -> Result<AgentControlResult> {
        self.rpc(|c| {
            c.control(AgentControlParams {
                id: id.clone(),
                action,
            })
        })
    }

    fn action(&mut self, action: demi_tui::HostAction) -> Result<Box<dyn demi_tui::ActionJob>> {
        let demi_tui::HostAction::Attach(id) = action;
        Ok(Box::new(attach::TuiAttach::new(self.paths.clone(), id)))
    }

    fn presence(&mut self, presence: TuiPresenceParams) -> Result<()> {
        self.presence = Some(presence.clone());
        self.rpc(|c| c.presence(presence)).map(drop)
    }
}
