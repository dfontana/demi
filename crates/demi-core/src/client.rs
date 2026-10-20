//! Local frontend contract. Capabilities are minted by trusted native startup, not
//! deserialized from a caller's claimed identity. This is not an authenticated RPC server.
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    Agent, AgentId, Command, ProposedToolCall, SearchHit, Snapshot, Store, TaskKind,
    context::{SearchPage, SearchRequest},
};

pub const CLIENT_SCHEMA_VERSION: u32 = 1;
pub const MAX_EVENT_BATCH: usize = 128;

/// A position in this database's durable event log, not a count of visible events.
/// Persist with the database identity and the same capability scope. Zero starts replay.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Cursor(pub i64);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum ClientCommand {
    CreateRoot {
        name: String,
    },
    Spawn {
        parent_id: AgentId,
        name: String,
        prompt: String,
    },
    /// Owner input only. Agent mail must use the host-authorized model-control path.
    Send {
        target_id: AgentId,
        text: String,
    },
    Steer {
        target_id: AgentId,
        text: String,
    },
    Cancel {
        target_id: AgentId,
    },
    Retry {
        target_id: AgentId,
    },
    SubmitTask {
        root_id: AgentId,
        text: String,
        kind: TaskKind,
        fanout: u8,
    },
}

impl From<ClientCommand> for Command {
    fn from(value: ClientCommand) -> Self {
        match value {
            ClientCommand::CreateRoot { name } => Self::CreateRoot { name },
            ClientCommand::Spawn {
                parent_id,
                name,
                prompt,
            } => Self::Spawn {
                parent_id,
                name,
                prompt,
            },
            ClientCommand::Send { target_id, text } => Self::Send {
                target_id,
                source_id: None,
                text,
            },
            ClientCommand::Steer { target_id, text } => Self::Steer { target_id, text },
            ClientCommand::Cancel { target_id } => Self::Cancel { target_id },
            ClientCommand::Retry { target_id } => Self::Retry { target_id },
            ClientCommand::SubmitTask {
                root_id,
                text,
                kind,
                fanout,
            } => Self::SubmitTask {
                root_id,
                text,
                kind,
                fanout,
            },
        }
    }
}

/// Durable acceptance only; provider/effect completion is observed separately.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Acceptance {
    pub schema_version: u32,
    pub command_id: String,
    pub agent_id: AgentId,
    pub cursor: Cursor,
}

/// Evidence actually present in existing rows, not a reconstructed security principal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EventOrigin {
    RecordedCommand,
    RecordedRun,
    /// The kernel emitted this event, but the row does not identify its initiator.
    Kernel,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EventEnvelope {
    pub schema_version: u32,
    pub cursor: Cursor,
    pub agent_id: AgentId,
    /// Only a verified recorded correlation; never inferred from the current active run.
    pub run_id: Option<String>,
    pub branch_id: Option<String>,
    pub origin: EventOrigin,
    pub kind: String,
    pub payload: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EventBatch {
    pub schema_version: u32,
    pub events: Vec<EventEnvelope>,
    /// Replay strictly after this position. Advances past invisible events when caught up.
    pub cursor: Cursor,
    pub has_more: bool,
    pub head: Cursor,
    /// Oldest supported `after` position. Currently zero: pruning is unsupported.
    pub retention_floor: Cursor,
}

/// State and log position are read atomically on the SQLite worker. Following after
/// `cursor` cannot lose a write between this read and the first replay poll.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClientSnapshot {
    pub schema_version: u32,
    pub snapshot: Snapshot,
    pub branch_id: Option<String>,
    pub agents: Vec<Agent>,
    pub conversation: Option<crate::conversation::ConversationView>,
    pub cursor: Cursor,
    pub retention_floor: Cursor,
}

#[derive(Clone)]
pub(crate) enum Scope {
    LocalOwner,
    Root(String),
}

/// An opaque, cloneable host-derived local capability. No Store/RunAuthority getter,
/// serializable principal, arbitrary actor ID, or model execution entry point.
#[derive(Clone)]
pub struct Client {
    pub(crate) store: Store,
    pub(crate) scope: Scope,
}

impl Store {
    /// TRUSTED NATIVE BOOTSTRAP ONLY. Holding Store already conveys local owner trust.
    /// A transport must authenticate independently before selecting/handing out a client.
    pub fn local_client(&self) -> Client {
        Client {
            store: self.clone(),
            scope: Scope::LocalOwner,
        }
    }
}

impl Client {
    /// Attenuate to one existing root. A scoped client can never broaden its scope.
    pub async fn for_root(&self, root_id: &str) -> Result<Self> {
        self.store
            .client_check_root(self.scope.clone(), root_id)
            .await?;
        Ok(Self {
            store: self.store.clone(),
            scope: Scope::Root(root_id.to_owned()),
        })
    }

    /// Stable keys are scoped by capability (owner or exact root), not by connection.
    /// Equal repeats return the original acceptance; changed content fails.
    pub async fn submit(&self, command_id: &str, command: ClientCommand) -> Result<Acceptance> {
        self.store
            .client_execute(self.scope.clone(), command_id, command.into())
            .await
    }

    /// A bounded, lossy channel from this same Store's trusted runtime. Filtering
    /// happens before returning telemetry; lag is explicit and has no log cursor.
    pub fn subscribe_progress(&self, runtime: &crate::Runtime) -> Result<ProgressSubscription> {
        Ok(ProgressSubscription {
            client: self.clone(),
            receiver: runtime.client_progress(&self.store)?,
        })
    }

    pub async fn agents(&self) -> Result<Vec<Agent>> {
        self.store.client_agents(self.scope.clone()).await
    }

    pub async fn snapshot(&self, agent_id: &str) -> Result<ClientSnapshot> {
        self.store
            .client_snapshot(self.scope.clone(), agent_id)
            .await
    }

    pub async fn search(&self, root_id: &str, query: &str, limit: usize) -> Result<Vec<SearchHit>> {
        self.store
            .client_search(self.scope.clone(), root_id, query, limit)
            .await
    }

    /// Strict root/optional-agent retrieval with bounded keyset pages. Search never
    /// selects provider context; even empty queries must authorize the requested root.
    pub async fn search_page(&self, request: SearchRequest) -> Result<SearchPage> {
        self.store
            .search_page_as(request, Some(self.scope.clone()))
            .await
    }

    pub async fn replay(&self, after: Cursor, limit: usize) -> Result<EventBatch> {
        ensure!(after.0 >= 0, "invalid event cursor");
        ensure!(
            (1..=MAX_EVENT_BATCH).contains(&limit),
            "invalid event batch size"
        );
        self.store
            .client_replay(self.scope.clone(), after, limit)
            .await
    }

    /// Pull-based follow: no producer queue/task and no writer waits for consumers.
    /// Persist the returned batch cursor only after consuming the entire batch.
    pub fn follow(&self, after: Cursor, limit: usize) -> Result<EventFollower> {
        ensure!(after.0 >= 0, "invalid event cursor");
        ensure!(
            (1..=MAX_EVENT_BATCH).contains(&limit),
            "invalid event batch size"
        );
        Ok(EventFollower {
            client: self.clone(),
            cursor: after,
            limit,
        })
    }
}

pub struct EventFollower {
    client: Client,
    cursor: Cursor,
    limit: usize,
}

impl EventFollower {
    pub fn cursor(&self) -> Cursor {
        self.cursor
    }

    /// Cancellation-safe read. No durable cursor is advanced by the server. A dropped
    /// follower can resume at the last fully processed batch; unacknowledged batches
    /// may be replayed, as with any crash between processing and checkpointing.
    pub async fn next_batch(&mut self) -> Result<EventBatch> {
        loop {
            let batch = self.client.replay(self.cursor, self.limit).await?;
            self.cursor = batch.cursor;
            if !batch.events.is_empty() {
                return Ok(batch);
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

/// Typed, untrusted model proposal data. There is deliberately no frontend dispatch
/// method: the runtime must retain RunAuthority and an active provider invocation.
/// The real control dispatcher decodes these same types before applying its grants,
/// routing, task identity, wait, and quota checks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelControl {
    SpawnAgent {
        name: String,
        prompt: String,
    },
    AwaitAgent {
        child_id: AgentId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task_epoch: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task_attempt: Option<i64>,
    },
    MessageAgent {
        target_id: AgentId,
        text: String,
    },
    RequestInput {
        question: String,
    },
}

impl ModelControl {
    pub fn from_proposal(call: &ProposedToolCall) -> Result<Self> {
        let args: Value = serde_json::from_str(&call.arguments_json)?;
        let object = args.as_object().context("invalid_arguments")?;
        if call.name == "await_agent"
            && (object.contains_key("task_epoch") || object.contains_key("task_attempt"))
        {
            ensure!(
                object.get("task_epoch").and_then(Value::as_i64).is_some()
                    && object.get("task_attempt").and_then(Value::as_i64).is_some(),
                "invalid_arguments"
            );
        }
        // Legacy provider proposals may include extra data such as actor_id. It is
        // ignored, never used as a principal; only the retained RunAuthority acts.
        let mut wrapper = serde_json::Map::new();
        wrapper.insert(call.name.clone(), args);
        Ok(serde_json::from_value(Value::Object(wrapper))?)
    }

    pub fn into_proposal(self, call_id: String) -> Result<ProposedToolCall> {
        let value = serde_json::to_value(self)?;
        let (name, args) = value
            .as_object()
            .context("invalid control")?
            .iter()
            .next()
            .context("invalid control")?;
        Ok(ProposedToolCall {
            id: call_id,
            name: name.clone(),
            arguments_json: serde_json::to_string(args)?,
        })
    }
}

/// Coarse best-effort telemetry has no durable event cursor. Missing it never loses
/// a final transcript/result. Runtime's existing bounded progress channel supplies it.
pub type TransientProgress = crate::ProviderProgress;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProgressUpdate {
    Progress(TransientProgress),
    Lagged,
    Closed,
}

pub struct ProgressSubscription {
    client: Client,
    receiver: tokio::sync::broadcast::Receiver<TransientProgress>,
}

impl ProgressSubscription {
    pub async fn next(&mut self) -> Result<ProgressUpdate> {
        loop {
            match self.receiver.recv().await {
                Ok(progress) => {
                    if self
                        .client
                        .store
                        .client_progress_allowed(self.client.scope.clone(), &progress)
                        .await?
                    {
                        return Ok(ProgressUpdate::Progress(progress));
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                    return Ok(ProgressUpdate::Lagged);
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                    return Ok(ProgressUpdate::Closed);
                }
            }
        }
    }
}
