//! Typed daemon operations shared by the CLI and the TUI host. Transport,
//! deadlines and refusal strings remain in the blocking client.

use demi_protocol::agent::{AgentRow, SpawnSpec};
use demi_protocol::attach::{AttachBeginParams, AttachEndParams, AttachStatus};
use demi_protocol::control::{
    AgentCommand, AgentControlParams, AgentControlResult, CompactParams, CompactResult,
    ConfigureParams, ConfigureResult, ModelsResult,
};
use demi_protocol::daemon::{
    AgentDetail, DaemonStatus, Disposition, Empty, IdParams, InterruptResult, RequestsListParams,
    RespondParams, SendParams, SpawnResult, StopParams, SubscribeParams, TuiPresenceParams, method,
};
use demi_protocol::history::{RemoveParams, RemoveResult, TranscriptPage, TranscriptParams};
use demi_protocol::interaction::InteractionRequest;
use demi_protocol::workspace::{ForgetWorkspaceParams, ForgetWorkspaceResult, WorkspaceParams};
use serde::{Serialize, de::DeserializeOwned};

use super::{AgentId, CallError, Client, Result, Value};

macro_rules! empty_methods {
    ($($name:ident: $method:ident => $reply:ty, $label:literal;)*) => {
        $(pub(crate) fn $name(&mut self) -> Result<$reply> {
            self.request(method::$method, &Empty::default(), $label)
        })*
    };
}

macro_rules! id_methods {
    ($($name:ident: $method:ident => $reply:ty, $label:literal;)*) => {
        $(pub(crate) fn $name(&mut self, id: &AgentId) -> Result<$reply> {
            self.request(method::$method, &IdParams { id: id.clone() }, $label)
        })*
    };
}

macro_rules! param_methods {
    ($($name:ident: $method:ident, $params:ty => $reply:ty, $label:literal;)*) => {
        $(pub(crate) fn $name(&mut self, params: $params) -> Result<$reply> {
            self.request(method::$method, &params, $label)
        })*
    };
}

impl Client {
    pub(super) fn request<P: Serialize, R: DeserializeOwned>(
        &mut self,
        method: &str,
        params: &P,
        label: &str,
    ) -> Result<R> {
        self.request_with_error(method, params, label)
            .map_err(|error| error.to_string())
    }

    pub(super) fn request_with_error<P: Serialize, R: DeserializeOwned>(
        &mut self,
        method: &str,
        params: &P,
        label: &str,
    ) -> std::result::Result<R, CallError> {
        let params = serde_json::to_value(params)
            .map_err(|error| CallError::message(format!("encode {method}: {error}")))?;
        let reply = self.call(method, params)?;
        serde_json::from_value(reply)
            .map_err(|error| CallError::message(format!("{label}: {error}")))
    }

    empty_methods! {
        daemon_status: DAEMON_STATUS => DaemonStatus, "decode daemon status";
        shutdown: DAEMON_SHUTDOWN => Empty, "decode shutdown";
        director_ensure: DIRECTOR_ENSURE => SpawnResult, "decode director";
        director_new: DIRECTOR_NEW => SpawnResult, "decode director";
        agents: AGENTS_LIST => Vec<AgentRow>, "decode agent rows";
    }

    id_methods! {
        agent: AGENTS_GET => AgentDetail, "decode agent";
        interrupt: AGENTS_INTERRUPT => InterruptResult, "decode interrupt";
        dequeue: AGENTS_DEQUEUE => InterruptResult, "decode dequeue";
        resume: AGENTS_RESUME => Empty, "decode resume";
        commands: AGENTS_COMMANDS => Vec<AgentCommand>, "decode slash commands";
        models: AGENTS_MODELS => ModelsResult, "decode models";
        attach_status: ATTACH_STATUS => Option<AttachStatus>, "invalid attach.status response";
    }

    param_methods! {
        spawn: AGENTS_SPAWN, SpawnSpec => SpawnResult, "decode spawn result";
        send: AGENTS_SEND, SendParams => Disposition, "decode send result";
        stop: AGENTS_STOP, StopParams => Empty, "decode stop result";
        remove: AGENTS_REMOVE, RemoveParams => RemoveResult, "decode remove result";
        compact: AGENTS_COMPACT, CompactParams => CompactResult, "decode compact result";
        configure: AGENTS_CONFIGURE, ConfigureParams => ConfigureResult, "decode configure result";
        control: AGENTS_CONTROL, AgentControlParams => AgentControlResult, "decode session control";
        transcript: TRANSCRIPT_GET, TranscriptParams => TranscriptPage, "decode transcript";
        requests: REQUESTS_LIST, RequestsListParams => Vec<InteractionRequest>, "decode inbox";
        respond: REQUESTS_RESPOND, RespondParams => Empty, "decode response";
        subscribe: EVENTS_SUBSCRIBE, SubscribeParams => Empty, "decode subscription";
        presence: TUI_PRESENCE, TuiPresenceParams => Empty, "decode presence";
        workspace_diff: WORKSPACES_DIFF, WorkspaceParams => String, "decode workspace diff";
        workspace_forget: WORKSPACES_FORGET, ForgetWorkspaceParams => ForgetWorkspaceResult, "decode workspace forget";
    }

    pub(crate) fn attach_release(
        &mut self,
        id: &AgentId,
    ) -> std::result::Result<AttachStatus, CallError> {
        self.request_with_error(
            method::ATTACH_RELEASE,
            &IdParams { id: id.clone() },
            "invalid attach.release response",
        )
    }

    /// Keep the raw begin reply until its lease id has been saved: even an
    /// invalid command payload must be followed by attach.end. The reply may
    /// take a day; the transport never retries it (see LONG_REPLIES).
    pub(crate) fn attach_begin(&mut self, id: &AgentId, force: bool) -> Result<Value> {
        self.request(
            method::ATTACH_BEGIN,
            &AttachBeginParams {
                id: id.clone(),
                force,
            },
            "invalid attach.begin response",
        )
    }

    pub(crate) fn attach_end(&mut self, id: &AgentId, lease_id: &str) -> Result<AttachStatus> {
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
