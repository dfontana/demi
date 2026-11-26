//! The JSON-RPC server on `demid.sock` (DESIGN §5). Same user only: the
//! peer uid must match. `hello` must come first and match the protocol
//! version.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use demi_protocol::PROTOCOL_VERSION;
use demi_protocol::agent::{Lifecycle, Role, SpawnSpec};
use demi_protocol::attach::{AttachBeginParams, AttachEndParams};
use demi_protocol::cache::CachePruneParams;
use demi_protocol::control::{
    AgentControlParams, CommandAction, CommandSource, CompactParams, ConfigureParams,
};
use demi_protocol::daemon::{
    AgentDetail, ClientKind, DaemonInfo, DaemonStatus, DirectorCreateParams, Empty, Hello,
    IdParams, InterruptResult, Notification, RequestsListParams, ResolveParams, RespondParams,
    RpcError, RpcRequest, RpcResponse, SendParams, StopParams, SubscribeParams, TuiPresenceParams,
};
use demi_protocol::daemon::{method as rpc_method, notification};
use demi_protocol::delivery::{BridgeAckParams, ResultParams, WaitParams, WaitResult};
use demi_protocol::history::{RemoveParams, RemoveWorkspace, TranscriptParams};
use demi_protocol::ids::{AgentId, Cursor};

use demi_protocol::mcp::McpCatalogParams;
use demi_protocol::meta::Origin;
use demi_protocol::review::{
    ReviewBindParams, ReviewCreateParams, ReviewGetParams, ReviewLeadPublishParams,
    ReviewManagement, ReviewPublishParams, ReviewRecordParams,
};
use demi_protocol::workspace::{ForgetWorkspaceParams, ForgetWorkspaceResult};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{broadcast, mpsc, oneshot};

use crate::agent::{AttachReleaseError, Cmd};
use crate::board_rpc;
use crate::daemon::Daemon;
use crate::registry::{AgentRecord, DeliveryState, RequestState, WorkspaceRecord};

const ACCEPT_BACKOFF: std::time::Duration = std::time::Duration::from_millis(100);

type RpcResult = std::result::Result<Value, RpcError>;

fn refused(e: impl Into<String>) -> RpcError {
    RpcError::new(RpcError::REFUSED, e)
}

fn agent(d: &Daemon, id: &AgentId) -> std::result::Result<AgentRecord, RpcError> {
    d.reg.require_agent(id).map_err(refused)
}

async fn reply(out: &mpsc::Sender<Out>, id: Option<Value>, result: RpcResult) {
    if let Some(id) = id {
        let _ = out.send(response(id, result).into()).await;
    }
}

fn ack_bridge(
    live_bridge: bool,
    pending: &mut HashMap<String, crate::delivery::BridgeBatch>,
    token: &str,
) -> RpcResult {
    if !live_bridge {
        return Err(refused("only a live bridge may acknowledge claims"));
    }
    if !crate::delivery::acknowledge_bridge_batch(pending, token) {
        return Err(refused("unknown, stale or foreign bridge claim token"));
    }
    Ok(json!({}))
}

fn caller_agent(d: &Daemon, id: &AgentId) -> std::result::Result<AgentRecord, RpcError> {
    d.reg
        .agent(id)
        .map_err(refused)?
        .ok_or_else(|| refused(format!("unknown caller agent {id}")))
}

fn agent_workspace(
    d: &Daemon,
    id: &AgentId,
) -> std::result::Result<(AgentRecord, WorkspaceRecord), RpcError> {
    let agent = agent(d, id)?;
    let workspace_id = agent
        .workspace_id
        .as_ref()
        .ok_or_else(|| refused(format!("agent {id} has no workspace")))?;
    let workspace = d
        .reg
        .workspace(workspace_id)
        .map_err(refused)?
        .ok_or_else(|| refused(format!("unknown workspace {workspace_id}")))?;
    Ok((agent, workspace))
}

fn params<T: DeserializeOwned>(v: Value) -> std::result::Result<T, RpcError> {
    serde_json::from_value(v).map_err(|e| RpcError::new(RpcError::INVALID_PARAMS, e.to_string()))
}

fn ok<T: Serialize>(v: T) -> RpcResult {
    Ok(serde_json::to_value(v).expect("results serialize"))
}

pub async fn serve(d: Arc<Daemon>, listener: UnixListener) {
    let uid = nix::unistd::getuid().as_raw();
    loop {
        let Ok((s, _)) = listener.accept().await else {
            tokio::time::sleep(ACCEPT_BACKOFF).await;
            continue;
        };
        match s.peer_cred() {
            Ok(c) if c.uid() == uid => {
                tokio::spawn(connection(d.clone(), s));
            }
            c => eprintln!("demid: rejected peer {c:?}"),
        }
    }
}

/// Lines queued for one client. Bounded: a subscriber that falls this far
/// behind is told it lagged and dropped, rather than buffered without limit.
const OUTBOX: usize = 4096;

fn response(id: Value, result: RpcResult) -> String {
    let (result, error) = match result {
        Ok(v) => (Some(v), None),
        Err(e) => (None, Some(e)),
    };
    let r = RpcResponse {
        jsonrpc: "2.0".into(),
        id,
        result,
        error,
    };
    serde_json::to_string(&r).expect("responses serialize")
}

struct Out {
    text: String,
    claim: Option<crate::delivery::Claim>,
}
impl From<String> for Out {
    fn from(text: String) -> Self {
        Self { text, claim: None }
    }
}

async fn connection(d: Arc<Daemon>, s: UnixStream) {
    let (r, mut w) = s.into_split();
    let (out, mut rx) = mpsc::channel::<Out>(OUTBOX);
    let writer = tokio::spawn(async move {
        while let Some(Out { mut text, claim }) = rx.recv().await {
            text.push('\n');
            if w.write_all(text.as_bytes()).await.is_err() {
                break;
            }
            if let Some(claim) = claim
                && let Err(e) = claim.commit(DeliveryState::Claimed)
            {
                eprintln!("demid: wait claim: {e}");
            }
        }
    });
    let mut r = BufReader::new(r);
    let mut buf = Vec::new();
    let mut greeted = false;
    let mut caller_id: Option<AgentId> = None;
    // Set only from a successful hello; review routes require this identity.
    let mut caller_kind: Option<ClientKind> = None;
    let mut tui_registration = None;
    let mut tasks = Vec::new();
    let mut registration = None;
    let (bridge_tx, mut bridge_rx) = mpsc::unbounded_channel::<crate::delivery::BridgeBatch>();
    // Original typed reservations, scoped to this connection's claim tokens.
    let mut bridge_acks = HashMap::<String, crate::delivery::BridgeBatch>::new();
    loop {
        // read_until is cancellation-safe but preserves partial bytes in buf.
        tokio::select! {
            read = r.read_until(b'\n', &mut buf) => match read { Ok(0) | Err(_) => break, Ok(_) => {} },
            Some(batch) = bridge_rx.recv() => {
                let token = loop {
                    let candidate = crate::util::ulid();
                    if !bridge_acks.contains_key(&candidate) {
                        break candidate;
                    }
                };
                let claim = batch.claim(token.clone());
                let push = json!({"jsonrpc":"2.0", "method":notification::BRIDGE_CLAIM, "params":claim});
                bridge_acks.insert(token, batch);
                if out.send(push.to_string().into()).await.is_err() { break }
                continue;
            }
        }
        let parsed = serde_json::from_slice(&buf);
        buf.clear();
        let req: RpcRequest = match parsed {
            Ok(r) => r,
            Err(e) => {
                let err = Err(RpcError::new(RpcError::PARSE, e.to_string()));
                let _ = out.send(response(Value::Null, err).into()).await;
                continue;
            }
        };
        let id = req.id.clone();
        // `daemon.shutdown` needs no hello, so `demi daemon restart` works
        // across protocol versions.
        if !greeted && req.method != rpc_method::HELLO && req.method != rpc_method::DAEMON_SHUTDOWN
        {
            if let Some(id) = id {
                let err = Err(RpcError::new(RpcError::VERSION, "call hello first"));
                let _ = out.send(response(id, err).into()).await;
            }
            continue;
        }
        match req.method.as_str() {
            rpc_method::HELLO => {
                let r = if greeted {
                    Err(refused("hello already completed on this connection"))
                } else {
                    match hello(&d, req.params) {
                        Ok((result, h)) => {
                            greeted = true;
                            caller_kind = Some(h.client);
                            caller_id = h.agent_id;
                            match h.client {
                                ClientKind::Tui if caller_id.is_none() => {
                                    d.notifications.capture_first_tui_environment(
                                        h.desktop_environment.unwrap_or_default(),
                                    );
                                    tui_registration = Some(d.notifications.register_tui());
                                }
                                ClientKind::Bridge => {
                                    if let Some(agent) = &caller_id {
                                        let (guard, mut rx) =
                                            crate::delivery::bridge(d.clone(), agent.clone());
                                        registration = Some(guard);
                                        let tx = bridge_tx.clone();
                                        tasks.push(tokio::spawn(async move {
                                            while let Some(batch) = rx.recv().await {
                                                if tx.send(batch).is_err() {
                                                    break;
                                                }
                                            }
                                        }));
                                    }
                                }
                                ClientKind::Cli | ClientKind::Tui | ClientKind::Mcp => {}
                            }
                            Ok(result)
                        }
                        Err(error) => Err(error),
                    }
                };
                reply(&out, id, r).await;
            }
            rpc_method::TUI_PRESENCE => {
                let result = if let Some(registration) = &tui_registration {
                    params::<TuiPresenceParams>(req.params).map(|presence| {
                        registration.update(presence);
                        json!({})
                    })
                } else {
                    Err(refused("only a TUI client may report focus and visibility"))
                };
                reply(&out, id, result).await;
            }
            rpc_method::DAEMON_SHUTDOWN => {
                let result = if caller_id.is_some() {
                    Err(refused("only the owner can stop the daemon"))
                } else {
                    // Preserve the pre-hello, cross-version owner restart path.
                    d.begin_shutdown();
                    Ok(json!({}))
                };
                reply(&out, id, result).await;
            }
            rpc_method::EVENTS_SUBSCRIBE => {
                if !is_owner_client(caller_kind, caller_id.as_ref()) {
                    reply(&out, id, Err(refused("the event stream is owner-only"))).await;
                    continue;
                }
                let p = params::<SubscribeParams>(req.params);
                // Subscribed before the reply: whatever a client reads after
                // it (lists, transcripts) is followed by every later change.
                let rx = d.bus.subscribe();
                let ok = p.as_ref().map(|_| json!({})).map_err(Clone::clone);
                reply(&out, id, ok).await;
                if let Ok(p) = p {
                    tasks.push(tokio::spawn(forward(d.clone(), p, rx, out.clone())));
                }
            }
            rpc_method::BRIDGE_ACK => {
                let result = params::<BridgeAckParams>(req.params)
                    .and_then(|p| ack_bridge(registration.is_some(), &mut bridge_acks, &p.token));
                reply(&out, id, result).await;
            }
            rpc_method::AGENTS_WAIT => {
                if let Some(id) = id {
                    let (d, out, caller) = (d.clone(), out.clone(), caller_id.clone());
                    tasks.push(tokio::spawn(async move {
                        let result = match params::<WaitParams>(req.params) {
                            Ok(p) => match authorize_wait(&d, caller.as_ref(), &p) {
                                Ok(()) => {
                                    crate::delivery::wait(d, caller, p).await.map_err(refused)
                                }
                                Err(e) => Err(e),
                            },
                            Err(e) => Err(e),
                        };
                        let message = match result {
                            Ok(claim) => Out {
                                text: response(
                                    id,
                                    ok(WaitResult {
                                        rendered_results: demi_protocol::envelope::format_results(
                                            &claim.deliveries,
                                        ),
                                        deliveries: claim.deliveries.clone(),
                                        owner_message: claim.owner_message,
                                    }),
                                ),
                                claim: Some(claim),
                            },
                            Err(e) => response(id, Err(e)).into(),
                        };
                        let _ = out.send(message).await;
                    }));
                }
            }
            // Everything else runs concurrently: a slow park doesn't hold up
            // the connection's other requests. Replies carry their ids.
            _ => {
                let (d, out, caller_id, caller_kind) =
                    (d.clone(), out.clone(), caller_id.clone(), caller_kind);
                tasks.push(tokio::spawn(async move {
                    let r = call(&d, &req.method, req.params, caller_id, caller_kind).await;
                    reply(&out, id, r).await;
                }));
            }
        }
        tasks.retain(|t| !t.is_finished());
    }
    for t in tasks {
        t.abort();
    }
    drop(registration);
    drop(bridge_acks);
    // Cancellation drops queued claims; disconnected waits never consume them.
    writer.abort();
    let _ = writer.await;
}

fn line(n: &Notification) -> String {
    let mut v = serde_json::to_value(n).expect("notifications serialize");
    v["jsonrpc"] = json!("2.0");
    v.to_string()
}

/// Pushes events and rows to one subscriber: first each `since` agent's
/// events after its cursor (from the ring, else from the logs), then live
/// ones, never repeating a cursor.
async fn forward(
    d: Arc<Daemon>,
    p: SubscribeParams,
    mut rx: broadcast::Receiver<Notification>,
    out: mpsc::Sender<Out>,
) {
    let wanted = |id: &AgentId| p.ids.as_ref().is_none_or(|ids| ids.contains(id));
    // false: stop forwarding (the client is gone or too far behind).
    let send = |n: &Notification| match out.try_send(line(n).into()) {
        Ok(()) => true,
        Err(mpsc::error::TrySendError::Full(_)) => {
            let out = out.clone();
            tokio::spawn(async move { out.send(line(&Notification::Lagged).into()).await });
            false
        }
        Err(mpsc::error::TrySendError::Closed(_)) => false,
    };
    let mut sent: HashMap<AgentId, Cursor> = HashMap::new();
    for (id, since) in &p.since {
        if !wanted(id) {
            continue;
        }
        sent.insert(id.clone(), *since);
        let ring = d
            .existing_handle(id)
            .and_then(|h| h.ring.lock().unwrap().after(*since));
        if let Some(backlog) = ring {
            for e in backlog {
                sent.insert(id.clone(), e.cursor);
                if !send(&Notification::Event(e)) {
                    return;
                }
            }
            continue;
        }
        let Ok(Some(rec)) = d.reg.agent(id) else {
            continue;
        };
        // Log replay can be long: it waits for the client instead of
        // overflowing its outbox.
        let (d2, out2, since) = (d.clone(), out.clone(), *since);
        let replayed = tokio::task::spawn_blocking(move || {
            let mut last = None;
            let r = crate::history::events_after(&d2, &rec, since, |e| {
                last = Some(e.cursor);
                out2.blocking_send(line(&Notification::Event(e)).into())
                    .is_ok()
            });
            (r, last)
        })
        .await;
        let Ok((r, last)) = replayed else {
            return;
        };
        if let Some(c) = last {
            sent.insert(id.clone(), c);
        }
        if out.is_closed() {
            return;
        }
        match r {
            Ok(true) => {}
            Ok(false) | Err(_) => {
                if let Err(e) = &r {
                    eprintln!("demid: replay {id}: {e}");
                }
                if !send(&Notification::Resync(IdParams { id: id.clone() })) {
                    return;
                }
            }
        }
    }
    loop {
        let n = match rx.recv().await {
            Ok(n) => n,
            // Too slow: the client must resubscribe from its last cursor.
            Err(broadcast::error::RecvError::Lagged(_)) => {
                let _ = out.send(line(&Notification::Lagged).into()).await;
                return;
            }
            Err(broadcast::error::RecvError::Closed) => return,
        };
        let forward = match &n {
            Notification::Event(e) => {
                let seen = sent.get(&e.agent_id).is_some_and(|c| e.cursor <= *c);
                if wanted(&e.agent_id) && !seen {
                    sent.insert(e.agent_id.clone(), e.cursor);
                    true
                } else {
                    false
                }
            }
            Notification::Row(r) => wanted(&r.id),
            Notification::RowRemoved(r) | Notification::Resync(r) => wanted(&r.id),
            // Bridge claims go only to the target agent's bridge, never to
            // ordinary event subscribers.
            Notification::Lagged | Notification::BridgeClaim(_) => false,
        };
        if forward && !send(&n) {
            return;
        }
    }
}

/// An actor's refusal as the wire reports it.
trait Refusal {
    fn into_rpc(self) -> RpcError;
}

impl Refusal for String {
    fn into_rpc(self) -> RpcError {
        refused(self)
    }
}

impl Refusal for AttachReleaseError {
    fn into_rpc(self) -> RpcError {
        let code = match &self {
            Self::NoActiveLease => RpcError::ATTACH_NO_ACTIVE_LEASE,
            Self::TooLate => RpcError::ATTACH_TOO_LATE,
            Self::SessionLocked { .. } => RpcError::ATTACH_SESSION_LOCKED,
            Self::ZmxSessionLive { .. } => RpcError::ATTACH_ZMX_SESSION_LIVE,
            Self::LeaseLost | Self::ProofUnavailable(_) => RpcError::REFUSED,
        };
        RpcError::new(code, self.to_string())
    }
}

/// Sends a command to an agent's actor and waits for its answer.
async fn ask<T, E: Refusal>(
    d: &Arc<Daemon>,
    id: &AgentId,
    make: impl FnOnce(oneshot::Sender<std::result::Result<T, E>>) -> Cmd,
) -> std::result::Result<T, RpcError> {
    let h = d.handle(id).map_err(refused)?;
    let (tx, rx) = oneshot::channel();
    h.tx.send(make(tx))
        .map_err(|_| refused("agent task ended"))?;
    rx.await
        .map_err(|_| refused("agent task ended"))?
        .map_err(Refusal::into_rpc)
}

fn hello(d: &Arc<Daemon>, p: Value) -> std::result::Result<(Value, Hello), RpcError> {
    let h: Hello = params(p)?;
    if h.protocol_version != PROTOCOL_VERSION {
        return Err(RpcError::new(
            RpcError::VERSION,
            format!(
                "protocol {} != daemon {PROTOCOL_VERSION}; run `demi daemon restart`",
                h.protocol_version
            ),
        ));
    }
    if let Some(id) = &h.agent_id {
        caller_agent(d, id)?;
    } else if matches!(h.client, ClientKind::Bridge | ClientKind::Mcp) {
        return Err(refused("an agent client must bind an agent id at hello"));
    }
    let result = DaemonInfo {
        daemon_version: env!("CARGO_PKG_VERSION").into(),
        protocol_version: PROTOCOL_VERSION,
        capabilities: vec![
            "attach.pi.zmx".into(),
            "review.v1".into(),
            "review.lead-handoff.v1".into(),
            "boards.v1".into(),
            "director.threads.v1".into(),
            "director.repo-choices.v1".into(),
            "boards.repo.v1".into(),
        ],
        notification_settings: d.cfg.notify,
    };
    Ok((
        serde_json::to_value(result).expect("hello result serializes"),
        h,
    ))
}

fn authorize_review(
    client: Option<ClientKind>,
    caller_id: Option<&AgentId>,
) -> std::result::Result<(), RpcError> {
    match (client, caller_id) {
        (Some(ClientKind::Cli | ClientKind::Tui), None) => Ok(()),
        _ => Err(refused(
            "feature review is available only to an unbound CLI or TUI owner client",
        )),
    }
}

fn authorize_lead_review(
    client: Option<ClientKind>,
    caller_id: Option<&AgentId>,
) -> std::result::Result<(), RpcError> {
    match (client, caller_id) {
        (Some(ClientKind::Bridge), Some(_)) => Ok(()),
        _ => Err(refused(
            "managed review handoff is available only to an identity-bound Demi bridge",
        )),
    }
}

fn descendant_workspace_artifact_reason(workspace: &WorkspaceRecord) -> Option<&'static str> {
    let path_is_present = match std::fs::symlink_metadata(&workspace.path) {
        Ok(_) => true,
        Err(error) => error.kind() != std::io::ErrorKind::NotFound,
    };
    if path_is_present {
        Some("retained workspace directory")
    } else if matches!(
        &workspace.state,
        crate::registry::WorkspaceState::Active | crate::registry::WorkspaceState::Creating
    ) {
        Some("unsettled workspace intent")
    } else {
        None
    }
}

fn registered_managed_workspace_roots(
    d: &Daemon,
) -> std::result::Result<Vec<std::path::PathBuf>, RpcError> {
    Ok(d.reg
        .workspaces()
        .map_err(refused)?
        .into_iter()
        .filter(|workspace| workspace.project_lead_id.is_some())
        .filter_map(|workspace| std::fs::canonicalize(workspace.path).ok())
        .collect())
}

/// Resolve and verify the only workspace a managed lead may publish from.
/// Descendant membership and artifacts are checked from persistent registry
/// provenance, not cwd or current jj ancestry alone.
fn managed_lead_review_context(
    d: &Daemon,
    lead_id: &AgentId,
) -> std::result::Result<(ReviewManagement, demi_protocol::ids::Timestamp), RpcError> {
    let lead = caller_agent(d, lead_id)?;
    if lead.role != Role::Worker {
        return Err(refused(
            "only an original project-lead worker may publish a managed handoff",
        ));
    }
    let workspace_id = lead
        .workspace_id
        .as_ref()
        .ok_or_else(|| refused("project lead has no registered workspace"))?;
    let workspace = d
        .reg
        .workspace(workspace_id)
        .map_err(refused)?
        .ok_or_else(|| refused(format!("project lead workspace {workspace_id} is missing")))?;
    if !workspace.state.is_active() || !workspace.owned {
        return Err(refused(format!(
            "project lead workspace {} is not an active Demi-managed workspace",
            workspace.id
        )));
    }
    if workspace.creator_id.as_ref() != Some(&lead.id)
        || workspace.project_lead_id.as_ref() != Some(&lead.id)
    {
        return Err(refused(
            "only the original creator of the project's retained lead workspace may publish its handoff",
        ));
    }
    let workspace_path = std::fs::canonicalize(&workspace.path)
        .map_err(|error| refused(format!("cannot verify lead workspace path: {error}")))?;
    let workspace_root = std::fs::canonicalize(d.cfg.paths.workspaces())
        .map_err(|error| refused(format!("cannot verify Demi workspace root: {error}")))?;
    let lead_cwd = std::fs::canonicalize(&lead.cwd)
        .map_err(|error| refused(format!("cannot verify project lead cwd: {error}")))?;
    if !workspace_path.starts_with(&workspace_root) || lead_cwd != workspace_path {
        return Err(refused(
            "project lead's cwd or workspace path no longer matches its registered workspace",
        ));
    }
    let base = workspace
        .base_commit
        .as_deref()
        .ok_or_else(|| refused("project lead workspace has no dispatch-time pinned base"))?;
    let plan = crate::workspace::Plan {
        repo: workspace.repo_root.clone(),
        path: workspace.path.clone(),
        name: workspace.jj_name.clone(),
        base: workspace.base.clone(),
    };
    d.cfg
        .jj
        .verify_workspace(&plan)
        .map_err(|error| refused(format!("cannot verify project lead workspace: {error}")))?;
    let (actual_workspace, actual_store) = d
        .cfg
        .jj
        .review_workspace(&workspace.path)
        .map_err(|error| refused(format!("cannot identify project lead workspace: {error}")))?;
    let expected_store = std::fs::canonicalize(&workspace.repo_root)
        .map_err(|error| refused(format!("cannot verify lead workspace store: {error}")))?;
    if actual_workspace != workspace_path || actual_store != expected_store {
        return Err(refused(
            "project lead workspace path or owning jj store changed since dispatch",
        ));
    }

    let all_workspaces = d.reg.workspaces().map_err(refused)?;
    let project_workspaces: Vec<_> = all_workspaces
        .iter()
        .filter(|candidate| candidate.project_lead_id.as_ref() == Some(&lead.id))
        .collect();
    for candidate in &project_workspaces {
        if candidate.id == workspace.id {
            continue;
        }
        if let Some(reason) = descendant_workspace_artifact_reason(candidate) {
            return Err(refused(format!(
                "managed handoff blocked by descendant {reason} {} at {}; fold its work and remove/forget it first",
                candidate.id,
                candidate.path.display()
            )));
        }
    }
    let descendant_workspace_ids: Vec<_> = project_workspaces
        .iter()
        .map(|candidate| &candidate.id)
        .collect();
    for other in d.reg.agents().map_err(refused)? {
        if other.id == lead.id {
            continue;
        }
        let shares_lead_workspace = other.workspace_id.as_ref() == Some(&workspace.id);
        let uses_project_workspace = other
            .workspace_id
            .as_ref()
            .is_some_and(|id| descendant_workspace_ids.contains(&id));
        let is_descendant = d
            .reg
            .has_ancestor(other.parent_id.clone(), &lead.id)
            .map_err(refused)?;
        if shares_lead_workspace || uses_project_workspace || is_descendant {
            return Err(refused(format!(
                "managed handoff blocked while descendant/member agent {} remains in the project; fold its changes, stop it, and remove it first",
                other.name
            )));
        }
    }

    let workspace_root = workspace_path
        .to_str()
        .ok_or_else(|| refused("project lead workspace path is not valid UTF-8"))?
        .to_owned();
    let pinned_base = base.to_owned();
    let verified_at = crate::util::now();
    Ok((
        ReviewManagement {
            lead_id: lead.id,
            lead_name: lead.name,
            workspace_id: workspace.id,
            workspace_name: workspace.jj_name,
            workspace_root,
            pinned_base,
        },
        verified_at,
    ))
}

async fn review_blocking<T>(
    work: impl FnOnce() -> std::result::Result<T, RpcError> + Send + 'static,
) -> RpcResult
where
    T: Serialize + Send + 'static,
{
    let value = tokio::task::spawn_blocking(work)
        .await
        .map_err(|e| refused(format!("review operation task failed: {e}")))??;
    ok(value)
}

fn is_in_subtree(
    d: &Daemon,
    root: &AgentId,
    target: &AgentId,
    include_root: bool,
) -> std::result::Result<bool, RpcError> {
    let target_agent = d.reg.agent(target).map_err(refused)?;
    if include_root && root == target {
        return Ok(target_agent.is_some());
    }
    let parent = target_agent.and_then(|agent| agent.parent_id);
    d.reg.has_ancestor(parent, root).map_err(refused)
}

/// Identity-bound reads can see the caller's tree, including its parent and
/// siblings; the owner sees the forest. Visibility is not mutation authority.
fn visible_agent(
    d: &Daemon,
    caller_id: Option<&AgentId>,
    target: &AgentId,
) -> std::result::Result<AgentRecord, RpcError> {
    let record = agent(d, target)?;
    if let Some(caller) = caller_id
        && d.reg.tree_root(caller).map_err(refused)? != d.reg.tree_root(target).map_err(refused)?
    {
        return Err(refused(format!("agent {target} is outside your tree")));
    }
    Ok(record)
}

fn visible_agents(
    d: &Daemon,
    caller_id: Option<&AgentId>,
) -> std::result::Result<Vec<AgentRecord>, RpcError> {
    let agents = d.reg.agents().map_err(refused)?;
    let Some(caller) = caller_id else {
        return Ok(agents);
    };
    let root = d.reg.tree_root(caller).map_err(refused)?;
    // Traverse the single registry snapshot, not one DB query per row.
    let mut children = HashMap::<_, Vec<_>>::new();
    for row in &agents {
        if let Some(parent) = &row.parent_id {
            children.entry(parent).or_default().push(&row.id);
        }
    }
    let mut visible = HashSet::new();
    let mut pending = vec![&root];
    while let Some(id) = pending.pop() {
        if visible.insert(id)
            && let Some(children) = children.get(id)
        {
            pending.extend(children);
        }
    }
    let ids: HashSet<AgentId> = visible.into_iter().cloned().collect();
    Ok(agents.into_iter().filter(|a| ids.contains(&a.id)).collect())
}

fn authorize_self_or_descendant(
    d: &Daemon,
    caller_id: Option<&AgentId>,
    target: &AgentId,
    verb: &str,
) -> std::result::Result<(), RpcError> {
    if caller_id == Some(target) {
        caller_agent(d, target)?;
        return Ok(());
    }
    authorize_target(d, caller_id, target, verb, false)
}

/// The owner reaches every agent. A bound caller can operate on its own
/// descendants and, for sends only, its parent. Directors have no peer reach.
fn authorize_target(
    d: &Daemon,
    caller_id: Option<&AgentId>,
    target: &AgentId,
    verb: &str,
    parent_ok: bool,
) -> std::result::Result<(), RpcError> {
    let Some(caller_id) = caller_id else {
        return Ok(());
    };
    agent(d, target)?;
    if caller_id == target {
        return Err(refused(format!(
            "an agent cannot {verb} itself; {target} is your own id (your parent is in your `agents` row)"
        )));
    }
    let caller = caller_agent(d, caller_id)?;
    if parent_ok && caller.parent_id.as_ref() == Some(target) {
        return Ok(());
    }
    if is_in_subtree(d, caller_id, target, false)? {
        return Ok(());
    }
    Err(refused(format!(
        "{target} is outside your reach: an agent may {verb} only {}its own descendants",
        if parent_ok { "its parent and " } else { "" }
    )))
}

/// Explicit waits must cover descendants only, just like implicit waits.
fn authorize_wait(
    d: &Daemon,
    caller_id: Option<&AgentId>,
    p: &WaitParams,
) -> std::result::Result<(), RpcError> {
    for id in p.ids.iter().flatten() {
        agent(d, id)?;
        authorize_target(d, caller_id, id, "wait on", false)?;
    }
    Ok(())
}

/// The text another agent's message shows its recipient, attributed like a
/// result (`<agent-result …>`). Human sends stay plain. Agent text stays a
/// command only when its first word names one of the recipient's runnable
/// non-built-in commands (`agents.commands`: the live list, or the last one
/// discovered when it is not running). Built-ins are never runnable through
/// a send, so `/name the branch` is wrapped like a path such as `/tmp/x`.
async fn attribute_message(
    d: &Arc<Daemon>,
    caller_id: Option<&AgentId>,
    target: &AgentId,
    text: String,
) -> std::result::Result<String, RpcError> {
    let Some(caller_id) = caller_id else {
        return Ok(text);
    };
    if let Some(name) = text
        .trim_start()
        .strip_prefix('/')
        .and_then(|body| body.split_ascii_whitespace().next())
        && let Ok(commands) = ask(d, target, |reply| Cmd::Commands { reply }).await
        && commands.iter().any(|c| {
            c.name == name
                && c.source != CommandSource::Builtin
                && c.action != CommandAction::AttachOnly
        })
    {
        return Ok(text);
    }
    let caller = caller_agent(d, caller_id)?;
    Ok(demi_protocol::envelope::format_agent_message(
        &caller.name,
        caller_id,
        &text,
    ))
}

fn caller_origin(d: &Daemon, caller_id: Option<&AgentId>) -> std::result::Result<Origin, RpcError> {
    let Some(id) = caller_id else {
        return Ok(Origin::Human);
    };
    let caller = caller_agent(d, id)?;
    Ok(if caller.role == Role::Director {
        Origin::Director
    } else {
        Origin::Agent
    })
}

/// An absent agent identity is owner authority only for the owner's CLI/TUI,
/// never for an unbound bridge or MCP connection.
fn is_owner_client(client: Option<ClientKind>, caller: Option<&AgentId>) -> bool {
    caller.is_none() && matches!(client, Some(ClientKind::Cli | ClientKind::Tui))
}

fn legacy_isolated_creator(target: &AgentRecord, ws: &WorkspaceRecord) -> bool {
    ws.creator_id.is_none()
        && target.workspace_id.as_ref() == Some(&ws.id)
        && ws.id.0 == target.id.0.to_ascii_lowercase()
        && matches!(
            &target.spec.workspace,
            Some(demi_protocol::agent::WorkspaceReq::Isolated { .. })
        )
}

fn removal_workspace(
    d: &Daemon,
    target: &AgentRecord,
) -> std::result::Result<Option<WorkspaceRecord>, RpcError> {
    let id = target
        .workspace_id
        .as_ref()
        .or(match &target.spec.workspace {
            Some(demi_protocol::agent::WorkspaceReq::Join { workspace_id }) => Some(workspace_id),
            _ => None,
        });
    id.map(|id| {
        d.reg
            .workspace(id)
            .map_err(refused)?
            .ok_or_else(|| refused(format!("workspace metadata missing for {id}")))
    })
    .transpose()
}

/// A managed descendant creator's workspace must be folded and deleted before
/// its row is removed, even for an owner removal. Owner policy may retain a
/// standalone lead's workspace. A joined target may only be reaped with `keep`.
fn authorize_remove_workspace(
    d: &Daemon,
    client: Option<ClientKind>,
    caller: Option<&AgentId>,
    target: &AgentRecord,
    workspace: RemoveWorkspace,
) -> std::result::Result<(), RpcError> {
    let Some(ws) = removal_workspace(d, target)? else {
        return if workspace == RemoveWorkspace::Keep {
            Ok(())
        } else {
            Err(refused("agent has no managed workspace to forget"))
        };
    };
    let path_exists = !crate::workspace::path_is_absent(&ws.path);
    let cleanup_needed = match ws.state {
        crate::registry::WorkspaceState::Forgotten => path_exists,
        crate::registry::WorkspaceState::Creating | crate::registry::WorkspaceState::Failed => {
            path_exists
        }
        crate::registry::WorkspaceState::Active => true,
    };
    let is_owner = is_owner_client(client, caller);
    let is_creator = ws.creator_id.as_ref() == Some(&target.id)
        || is_owner && legacy_isolated_creator(target, &ws);

    if is_owner {
        if !is_creator && workspace != RemoveWorkspace::Keep {
            return Err(refused(format!(
                "agent {} did not create workspace {}; joined or unknown workspaces cannot be forgotten through agent removal",
                target.id, ws.id
            )));
        }
        let managed_descendant = ws.project_lead_id.as_ref() != Some(&target.id);
        if is_creator
            && managed_descendant
            && cleanup_needed
            && workspace != RemoveWorkspace::Forget
        {
            return Err(refused(format!(
                "remove agent {} with workspace=forget so its managed descendant workspace is not orphaned",
                target.id
            )));
        }
        return Ok(());
    }
    let Some(caller) = caller else {
        return Err(refused(
            "only the owner CLI/TUI may remove an agent without an agent identity",
        ));
    };

    // A registered director acts for the owner only for explicit combined
    // cleanup of its own direct project lead. Use the parent identity, not
    // ordinary director reach (which would also include other trees).
    if workspace == RemoveWorkspace::Forget
        && target.parent_id.as_ref() == Some(caller)
        && ws.owned
        && ws.creator_id.as_ref() == Some(&target.id)
        && ws.project_lead_id.as_ref() == Some(&target.id)
        && matches!(
            target.spec.workspace,
            Some(demi_protocol::agent::WorkspaceReq::Isolated { .. })
        )
        && caller_origin(d, Some(caller))? == Origin::Director
    {
        // The actor still checks lifecycle, writer/lease, children, all
        // workspace users and the actual jj workspace before deleting.
        return Ok(());
    }

    if is_creator {
        if ws.creator_id.as_ref() != Some(&target.id)
            || ws.project_lead_id.as_ref() != Some(caller)
            || !is_in_subtree(d, caller, &target.id, true)?
        {
            return Err(refused(format!(
                "only the workspace's project lead can remove agent {} with its workspace",
                target.id
            )));
        }
        if cleanup_needed && workspace != RemoveWorkspace::Forget {
            return Err(refused(format!(
                "fold agent {}'s independent workspace, then remove it with workspace=forget",
                target.id
            )));
        }
        return Ok(());
    }

    // Keeping a joined descendant is safe even when its creator is a
    // grandparent outside this caller's own subtree. It never grants delete.
    if ws.creator_id.is_none()
        && matches!(
            &target.spec.workspace,
            Some(demi_protocol::agent::WorkspaceReq::Isolated { .. })
        )
    {
        return Err(refused(format!(
            "workspace {} has no recorded creator; only the owner can remove it",
            ws.id
        )));
    }
    if workspace == RemoveWorkspace::Keep {
        return Ok(());
    }
    if ws.creator_id.is_none() {
        return Err(refused(format!(
            "workspace {} has no recorded creator; only the owner can remove it",
            ws.id
        )));
    }
    Err(refused(format!(
        "agent {} joined a workspace it did not create; joined-agent removal cannot forget it",
        target.id
    )))
}

fn authorize_workspace_forget(
    d: &Daemon,
    client: Option<ClientKind>,
    caller: Option<&AgentId>,
    target: &AgentRecord,
    ws: &WorkspaceRecord,
    delete_dir: bool,
) -> std::result::Result<(), RpcError> {
    let owner = is_owner_client(client, caller);
    if ws.creator_id.as_ref() != Some(&target.id) && !(owner && legacy_isolated_creator(target, ws))
    {
        return Err(refused(format!(
            "agent {} did not create workspace {}; joined agents cannot forget it",
            target.id, ws.id
        )));
    }
    let managed_descendant = ws
        .creator_id
        .as_ref()
        .is_some_and(|creator| ws.project_lead_id.as_ref() != Some(creator));
    if managed_descendant
        && !delete_dir
        && (ws.state.is_active() || !crate::workspace::path_is_absent(&ws.path))
    {
        return Err(refused(format!(
            "managed descendant workspace {} must be forgotten with delete_dir=true so it remains addressable for reaping",
            ws.id
        )));
    }
    if owner {
        return Ok(());
    }
    let Some(caller) = caller else {
        return Err(refused(
            "workspace forgetting is owner-only for unbound clients",
        ));
    };
    if ws.project_lead_id.as_ref() != Some(caller) || !is_in_subtree(d, caller, &target.id, true)? {
        return Err(refused(format!(
            "standalone forget of workspace {} requires owner CLI/TUI or its project lead acting within its tree",
            ws.id
        )));
    }
    Ok(())
}

async fn call(
    d: &Arc<Daemon>,
    method: &str,
    p: Value,
    caller_id: Option<AgentId>,
    caller_kind: Option<ClientKind>,
) -> RpcResult {
    if matches!(method, rpc_method::CACHE_LIST | rpc_method::CACHE_PRUNE)
        && !is_owner_client(caller_kind, caller_id.as_ref())
    {
        return Err(refused("cache management is owner-only"));
    }
    // Reject before parameter decoding or scheduling any review I/O.
    if matches!(
        method,
        rpc_method::REVIEW_LIST
            | rpc_method::REVIEW_GET
            | rpc_method::REVIEW_CREATE
            | rpc_method::REVIEW_PUBLISH
            | rpc_method::REVIEW_RECORD
            | rpc_method::REVIEW_BIND
    ) {
        authorize_review(caller_kind, caller_id.as_ref())?;
    }
    if method == rpc_method::REVIEW_LEAD_PUBLISH {
        authorize_lead_review(caller_kind, caller_id.as_ref())?;
    }
    match method {
        rpc_method::BOARDS_THREADS => board_rpc::call(&d.reg, method, p, caller_id.as_ref()),
        rpc_method::BOARDS_THREAD => board_rpc::call(&d.reg, method, p, caller_id.as_ref()),
        rpc_method::BOARDS_POST => board_rpc::call(&d.reg, method, p, caller_id.as_ref()),
        rpc_method::BOARDS_REPOS => board_rpc::call(&d.reg, method, p, caller_id.as_ref()),
        rpc_method::BOARDS_REPO_THREADS => board_rpc::call(&d.reg, method, p, caller_id.as_ref()),
        rpc_method::BOARDS_REPO_THREAD => board_rpc::call(&d.reg, method, p, caller_id.as_ref()),
        rpc_method::BOARDS_REPO_POST => board_rpc::call(&d.reg, method, p, caller_id.as_ref()),
        rpc_method::DAEMON_STATUS => {
            let agents = visible_agents(d, caller_id.as_ref())?;
            let running = agents
                .iter()
                .filter(|a| a.lifecycle == Lifecycle::Running)
                .count();
            ok(DaemonStatus {
                agents: agents.len() as u32,
                running: running as u32,
                pid: std::process::id(),
                uptime_ms: d.started.elapsed().as_millis() as u64,
            })
        }
        rpc_method::DIRECTOR_ENSURE => {
            if !is_owner_client(caller_kind, caller_id.as_ref()) {
                return Err(refused("only the owner can ensure the primary director"));
            }
            ok(d.ensure_director().await.map_err(refused)?)
        }
        rpc_method::DIRECTOR_NEW => {
            if !is_owner_client(caller_kind, caller_id.as_ref()) {
                return Err(refused("only the owner can replace the primary director"));
            }
            ok(d.new_director().await.map_err(refused)?)
        }
        rpc_method::DIRECTOR_REPOS => {
            if !is_owner_client(caller_kind, caller_id.as_ref()) {
                return Err(refused(
                    "only the owner can browse director repository choices",
                ));
            }
            let mut choices: Vec<_> = d
                .director_repo_choices()
                .await
                .map_err(refused)?
                .into_values()
                .map(|(_, choice)| choice)
                .collect();
            choices.sort_by(|a, b| a.repo_root.cmp(&b.repo_root));
            ok(choices)
        }
        rpc_method::DIRECTOR_CREATE => {
            let origin = if is_owner_client(caller_kind, caller_id.as_ref()) {
                Origin::Human
            } else if let (Some(ClientKind::Bridge), Some(id)) = (caller_kind, caller_id.as_ref())
                && caller_agent(d, id)?.is_root_director()
            {
                Origin::Director
            } else {
                return Err(refused(
                    "only the owner or a director's bridge can launch a director thread",
                ));
            };
            let p: DirectorCreateParams = params(p)?;
            let task = p.task.filter(|t| !t.trim().is_empty()).map(|task| {
                if origin == Origin::Director {
                    format!("Director-provided starting task for this independent thread (not an owner message):\n\n{task}")
                } else {
                    task
                }
            });
            ok(d.create_director(p.name, task, origin, p.repo_keys)
                .await
                .map_err(refused)?)
        }
        rpc_method::AGENTS_LIST => {
            let rows: crate::util::Result<Vec<_>> = visible_agents(d, caller_id.as_ref())?
                .iter()
                .map(|a| d.reg.row(a))
                .collect();
            ok(rows.map_err(refused)?)
        }
        rpc_method::MCP_CATALOG => {
            let p: McpCatalogParams = params(p)?;
            ok(crate::mcp::catalog(&d.cfg.pi_agent_dir, &p.cwd).map_err(refused)?)
        }
        rpc_method::CACHE_LIST => {
            let _: Empty = params(p)?;
            ok(crate::cache::list(d).await.map_err(refused)?)
        }
        rpc_method::CACHE_PRUNE => {
            let p: CachePruneParams = params(p)?;
            ok(crate::cache::prune(d, &p.scope_id, p.apply)
                .await
                .map_err(refused)?)
        }
        rpc_method::REVIEW_LIST => {
            let _: Empty = params(p)?;
            let db = d.cfg.paths.review_db();
            review_blocking(move || crate::review::list(&db)).await
        }
        rpc_method::REVIEW_GET => {
            let p: ReviewGetParams = params(p)?;
            let db = d.cfg.paths.review_db();
            review_blocking(move || crate::review::get(&db, p)).await
        }
        rpc_method::REVIEW_CREATE => {
            let p: ReviewCreateParams = params(p)?;
            let db = d.cfg.paths.review_db();
            let jj = d.cfg.jj.clone();
            review_blocking(move || crate::review::create(&db, &jj, p)).await
        }
        rpc_method::REVIEW_PUBLISH => {
            let p: ReviewPublishParams = params(p)?;
            let db = d.cfg.paths.review_db();
            let d = d.clone();
            review_blocking(move || {
                let managed_roots = registered_managed_workspace_roots(&d)?;
                crate::review::publish_checked(&db, &d.cfg.jj, p, &managed_roots)
            })
            .await
        }
        rpc_method::REVIEW_LEAD_PUBLISH => {
            let p: ReviewLeadPublishParams = params(p)?;
            let lead_id = caller_id
                .clone()
                .ok_or_else(|| refused("managed review handoff requires a bound project lead"))?;
            let db = d.cfg.paths.review_db();
            let d = d.clone();
            review_blocking(move || {
                let (managed, verified_at) = managed_lead_review_context(&d, &lead_id)?;
                crate::review::lead_publish(&db, &d.cfg.jj, p, managed, verified_at)
            })
            .await
        }
        rpc_method::REVIEW_RECORD => {
            let p: ReviewRecordParams = params(p)?;
            let db = d.cfg.paths.review_db();
            review_blocking(move || crate::review::record(&db, p)).await
        }
        rpc_method::REVIEW_BIND => {
            let p: ReviewBindParams = params(p)?;
            let db = d.cfg.paths.review_db();
            review_blocking(move || crate::review::bind(&db, p)).await
        }
        rpc_method::AGENTS_GET => {
            let p: IdParams = params(p)?;
            let rec = visible_agent(d, caller_id.as_ref(), &p.id)?;
            // Like `requests.list`, an identity-bound caller sees request
            // bodies only for its descendants; the row (and its count) stays.
            // Consistency for the native tools, not an access control.
            let requests = match &caller_id {
                Some(caller) if !is_in_subtree(d, caller, &p.id, false)? => Vec::new(),
                _ => d.reg.open_requests(Some(&p.id)).map_err(refused)?,
            };
            ok(AgentDetail {
                row: d.reg.row(&rec).map_err(refused)?,
                requests,
            })
        }
        rpc_method::AGENTS_RESOLVE => {
            let p: ResolveParams = params(p)?;
            let rec = if caller_id.is_some() {
                crate::registry::Registry::resolve_agent_from(
                    &p.agent,
                    visible_agents(d, caller_id.as_ref())?,
                )
            } else {
                d.reg.resolve_agent(&p.agent)
            }
            .map_err(refused)?;
            ok(d.reg.row(&rec).map_err(refused)?)
        }
        rpc_method::AGENTS_SPAWN => {
            let spec: SpawnSpec = params(p)?;
            ok(d.spawn(spec, caller_id.as_ref()).await.map_err(refused)?)
        }
        rpc_method::AGENTS_SEND => {
            let p: SendParams = params(p)?;
            authorize_target(d, caller_id.as_ref(), &p.id, "send to", true)?;
            let text = attribute_message(d, caller_id.as_ref(), &p.id, p.text).await?;
            let mode = p.mode;
            let origin = caller_origin(d, caller_id.as_ref())?;
            ok(ask(d, &p.id, |reply| Cmd::Send {
                text,
                mode,
                origin,
                reply,
            })
            .await?)
        }
        rpc_method::AGENTS_RESULT => {
            let p: ResultParams = params(p)?;
            visible_agent(d, caller_id.as_ref(), &p.id)?;
            ok(d.reg.result(&p.id, p.full).map_err(refused)?)
        }
        rpc_method::AGENTS_COMMANDS => {
            let p: IdParams = params(p)?;
            visible_agent(d, caller_id.as_ref(), &p.id)?;
            ok(ask(d, &p.id, |reply| Cmd::Commands { reply }).await?)
        }
        rpc_method::AGENTS_COMPACT => {
            let p: CompactParams = params(p)?;
            authorize_self_or_descendant(d, caller_id.as_ref(), &p.id, "compact")?;
            ok(ask(d, &p.id, |reply| Cmd::Compact {
                instructions: p.instructions,
                reply,
            })
            .await?)
        }
        rpc_method::AGENTS_CONFIGURE => {
            let p: ConfigureParams = params(p)?;
            authorize_self_or_descendant(d, caller_id.as_ref(), &p.id, "configure")?;
            if p.model.as_deref().is_some_and(str::is_empty)
                || p.thinking.as_deref().is_some_and(str::is_empty)
            {
                return Err(RpcError::new(
                    RpcError::INVALID_PARAMS,
                    "model and thinking values must not be empty",
                ));
            }
            ok(ask(d, &p.id, |reply| Cmd::Configure {
                model: p.model,
                thinking: p.thinking,
                reply,
            })
            .await?)
        }
        rpc_method::AGENTS_MODELS => {
            let p: IdParams = params(p)?;
            visible_agent(d, caller_id.as_ref(), &p.id)?;
            ok(ask(d, &p.id, |reply| Cmd::Models { reply }).await?)
        }
        rpc_method::AGENTS_CONTROL => {
            let p: AgentControlParams = params(p)?;
            authorize_self_or_descendant(d, caller_id.as_ref(), &p.id, "control")?;
            ok(ask(d, &p.id, |reply| Cmd::Control {
                action: p.action,
                reply,
            })
            .await?)
        }
        rpc_method::AGENTS_INTERRUPT => {
            let p: IdParams = params(p)?;
            authorize_target(d, caller_id.as_ref(), &p.id, "interrupt", false)?;
            let cleared = ask(d, &p.id, |reply| Cmd::Interrupt { reply }).await?;
            ok(InterruptResult { cleared })
        }
        rpc_method::AGENTS_DEQUEUE => {
            let p: IdParams = params(p)?;
            if caller_id.is_some() {
                return Err(refused("only the owner can dequeue queued messages"));
            }
            let cleared = ask(d, &p.id, |reply| Cmd::Dequeue { reply }).await?;
            ok(InterruptResult { cleared })
        }
        rpc_method::AGENTS_STOP => {
            let p: StopParams = params(p)?;
            authorize_target(d, caller_id.as_ref(), &p.id, "stop", false)?;
            let mode = p.mode;
            ask(d, &p.id, |reply| Cmd::Stop { mode, reply }).await?;
            ok(json!({}))
        }
        rpc_method::AGENTS_REMOVE => {
            let p: RemoveParams = params(p)?;
            let target = agent(d, &p.id)?;
            authorize_target(d, caller_id.as_ref(), &p.id, "remove", false)?;
            authorize_remove_workspace(d, caller_kind, caller_id.as_ref(), &target, p.workspace)?;
            ok(ask(d, &p.id, |reply| Cmd::Remove {
                workspace: p.workspace,
                reply,
            })
            .await?)
        }
        rpc_method::AGENTS_RESUME => {
            let p: IdParams = params(p)?;
            authorize_self_or_descendant(d, caller_id.as_ref(), &p.id, "resume")?;
            ask(d, &p.id, |reply| Cmd::Resume { reply }).await?;
            ok(json!({}))
        }
        rpc_method::WORKSPACES_DIFF => {
            let p: IdParams = params(p)?;
            visible_agent(d, caller_id.as_ref(), &p.id)?;
            let (agent, workspace) = agent_workspace(d, &p.id)?;
            let workspace_id = workspace.id.clone();
            let _workspace_guard = d.lock_launch_workspace(&agent).await.map_err(refused)?;
            let base = workspace
                .base_commit
                .ok_or_else(|| refused("workspace has no pinned base"))?;
            let (jj, path) = (d.cfg.jj.clone(), workspace.path.clone());
            let result = tokio::task::spawn_blocking(move || jj.diff_with_stat(&path, &base))
                .await
                .map_err(|e| refused(format!("jj diff task: {e}")))?
                .map_err(|e| {
                    if !e.is_stale() {
                        return refused(e.to_string());
                    }
                    d.mark_workspace_stale(&workspace_id);
                    refused(format!(
                        "workspace {} is stale: its commit was rewritten from another workspace. Demi runs `jj workspace update-stale` there before the agent's next turn; to look now while the agent is idle, run it yourself in {}",
                        workspace.jj_name,
                        workspace.path.display()
                    ))
                })?;
            d.reg
                .set_workspace_diffstat(&workspace_id, &result.1)
                .map_err(refused)?;
            d.publish_row(&agent.id);
            ok(result.0)
        }
        rpc_method::WORKSPACES_FORGET => {
            let p: ForgetWorkspaceParams = params(p)?;
            let (target, workspace) = agent_workspace(d, &p.id)?;
            authorize_workspace_forget(
                d,
                caller_kind,
                caller_id.as_ref(),
                &target,
                &workspace,
                p.delete_dir,
            )?;
            let forgot = d
                .forget_workspace(&workspace, p.delete_dir, None)
                .await
                .map_err(refused)?;
            ok(ForgetWorkspaceResult {
                path: workspace.path,
                kept_edits: forgot.kept_edits,
                cache_warning: forgot.cache_warning,
            })
        }
        rpc_method::ATTACH_BEGIN => {
            let p: AttachBeginParams = params(p)?;
            authorize_self_or_descendant(d, caller_id.as_ref(), &p.id, "attach to")?;
            ok(ask(d, &p.id, |reply| Cmd::AttachBegin {
                force: p.force,
                reply,
            })
            .await?)
        }
        rpc_method::ATTACH_END => {
            let p: AttachEndParams = params(p)?;
            authorize_self_or_descendant(d, caller_id.as_ref(), &p.id, "end attachment to")?;
            ok(ask(d, &p.id, |reply| Cmd::AttachEnd {
                lease_id: p.lease_id,
                reply,
            })
            .await?)
        }
        rpc_method::ATTACH_RELEASE => {
            let p: IdParams = params(p)?;
            authorize_self_or_descendant(d, caller_id.as_ref(), &p.id, "release attachment to")?;
            ok(ask(d, &p.id, |reply| Cmd::AttachRelease { reply }).await?)
        }
        rpc_method::ATTACH_STATUS => {
            let p: IdParams = params(p)?;
            visible_agent(d, caller_id.as_ref(), &p.id)?;
            ok(d.reg.lease(&p.id).map_err(refused)?.map(|l| l.status))
        }
        rpc_method::TRANSCRIPT_GET => {
            let p: TranscriptParams = params(p)?;
            let limit = p.limit.unwrap_or(crate::history::DEFAULT_LIMIT);
            if !(1..=demi_protocol::history::MAX_LIMIT).contains(&limit) {
                return Err(RpcError::new(
                    RpcError::INVALID_PARAMS,
                    format!(
                        "transcript limit must be between 1 and {}",
                        demi_protocol::history::MAX_LIMIT
                    ),
                ));
            }
            let rec = visible_agent(d, caller_id.as_ref(), &p.id)?;
            let before = p.before;
            let live = if let Some(h) = d.existing_handle(&p.id) {
                let (tx, rx) = oneshot::channel();
                h.tx.send(Cmd::Transcript {
                    before,
                    limit,
                    reply: tx,
                })
                .map_err(|_| refused("agent task ended"))?;
                rx.await.map_err(|_| refused("agent task ended"))?
            } else {
                None
            };
            let d = d.clone();
            ok(tokio::task::spawn_blocking(move || {
                crate::history::page(&d, rec, before, limit, live)
            })
            .await
            .map_err(|e| refused(e.to_string()))?
            .map_err(refused)?)
        }
        rpc_method::REQUESTS_LIST => {
            let p: RequestsListParams = params(p)?;
            let (root, subtree, exclude_root) = match (&caller_id, p.agent_id) {
                (Some(caller), Some(agent_id)) => {
                    if !is_in_subtree(d, caller, &agent_id, false)? {
                        return Err(refused("requests are outside the caller's subtree"));
                    }
                    (Some(agent_id), p.subtree, false)
                }
                (Some(caller), None) => (Some(caller.clone()), true, true),
                (None, Some(agent_id)) => (Some(agent_id), p.subtree, false),
                (None, None) => (None, false, false),
            };
            let requests = if let Some(root) = root {
                let ids: Vec<_> = if subtree {
                    d.reg
                        .agents()
                        .map_err(refused)?
                        .into_iter()
                        .filter_map(|agent| {
                            if exclude_root && agent.id == root {
                                return None;
                            }
                            match is_in_subtree(d, &root, &agent.id, true) {
                                Ok(true) => Some(Ok(agent.id)),
                                Ok(false) => None,
                                Err(error) => Some(Err(error)),
                            }
                        })
                        .collect::<std::result::Result<_, _>>()?
                } else {
                    vec![root]
                };
                let mut requests = Vec::new();
                for id in ids {
                    requests.extend(d.reg.open_requests(Some(&id)).map_err(refused)?);
                }
                requests.sort_by(|a, b| {
                    a.created_at
                        .cmp(&b.created_at)
                        .then_with(|| a.id.cmp(&b.id))
                });
                requests
            } else {
                d.reg.open_requests(None).map_err(refused)?
            };
            ok(requests)
        }
        rpc_method::REQUESTS_RESPOND => {
            let p: RespondParams = params(p).map_err(|e| {
                RpcError::new(
                    RpcError::INVALID_PARAMS,
                    format!(
                        "{}; response must be {{\"kind\":\"elicitation\",\"response\":{{\"action\":\"accept\",\"content\":{{\"answer\":...}}}}}} (or action decline/cancel) or {{\"kind\":\"permission\",\"response\":{{\"outcome\":{{\"outcome\":\"selected\",\"optionId\":...}}}}}}; the native answer tool also takes answer/content/action/option_id",
                        e.message
                    ),
                )
            })?;
            let (req, state) = d
                .reg
                .request(&p.request_id)
                .map_err(refused)?
                .ok_or_else(|| refused(format!("unknown request {}", p.request_id)))?;
            if let Some(caller) = caller_id.as_ref()
                && !is_in_subtree(d, caller, &req.agent_id, false)?
            {
                return Err(refused("request is outside the caller's subtree"));
            }
            if matches!(state, RequestState::Answered | RequestState::Answering) {
                return Err(refused("already answered"));
            }
            if state != RequestState::Open {
                return Err(refused(format!("request is {state}")));
            }
            let (request_id, native_id, response) = (p.request_id, req.native_id, p.response);
            ask(d, &req.agent_id, |reply| Cmd::Respond {
                request_id,
                native_id,
                response,
                reply,
            })
            .await?;
            ok(json!({}))
        }
        _ => Err(RpcError::new(
            RpcError::METHOD_NOT_FOUND,
            format!("unknown method {method}"),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn connected_rpc(
        d: Arc<Daemon>,
        socket: std::path::PathBuf,
    ) -> (
        tokio::task::JoinHandle<()>,
        tokio::io::BufReader<UnixStream>,
    ) {
        let listener = UnixListener::bind(&socket).unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            connection(d, stream).await;
        });
        let stream = UnixStream::connect(socket).await.unwrap();
        (server, BufReader::new(stream))
    }

    async fn rpc(reader: &mut BufReader<UnixStream>, request: Value) -> RpcResponse {
        let mut request = serde_json::to_vec(&request).unwrap();
        request.push(b'\n');
        reader.get_mut().write_all(&request).await.unwrap();

        let mut response = Vec::new();
        tokio::time::timeout(
            std::time::Duration::from_secs(3),
            reader.read_until(b'\n', &mut response),
        )
        .await
        .unwrap()
        .unwrap();
        serde_json::from_slice(&response).unwrap()
    }

    #[tokio::test]
    async fn cache_rpc_is_owner_only_before_parameter_parsing() {
        use crate::daemon::test_support::{record, scratch_daemon};

        let (temp, d) = scratch_daemon();
        let caller = record("cache-caller".into());
        d.reg.insert_agent(&caller).unwrap();
        let (server, mut client) = connected_rpc(d, temp.path().join("cache.sock")).await;
        let hello = rpc(
            &mut client,
            json!({"jsonrpc":"2.0", "id":1, "method":rpc_method::HELLO,
                "params":{"client":"cli", "protocolVersion":PROTOCOL_VERSION,
                    "agentId":caller.id}}),
        )
        .await;
        assert!(hello.error.is_none());

        for (id, method) in [(2, rpc_method::CACHE_LIST), (3, rpc_method::CACHE_PRUNE)] {
            let response = rpc(
                &mut client,
                json!({"jsonrpc":"2.0", "id":id, "method":method, "params":null}),
            )
            .await;
            let error = response.error.unwrap();
            assert_eq!(error.code, RpcError::REFUSED);
            assert!(error.message.contains("owner-only"));
        }

        drop(client);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn board_rpc_transport_requires_greeting_and_advertises_capability() {
        use crate::daemon::test_support::{record, scratch_daemon};

        let (temp, d) = scratch_daemon();
        let caller = record("board-caller".into());
        d.reg.insert_agent(&caller).unwrap();

        let (server, mut client) = connected_rpc(d, temp.path().join("board.sock")).await;
        let response = rpc(
            &mut client,
            json!({"jsonrpc":"2.0", "id":1, "method":rpc_method::BOARDS_THREADS,
                "params":{"parentId":caller.id}}),
        )
        .await;
        assert_eq!(response.error.unwrap().code, RpcError::VERSION);

        let hello = rpc(
            &mut client,
            json!({"jsonrpc":"2.0", "id":2, "method":rpc_method::HELLO,
                "params":{"client":"cli", "protocolVersion":PROTOCOL_VERSION,
                    "agentId":caller.id}}),
        )
        .await;
        let hello = hello.result.unwrap();
        assert!(
            hello["capabilities"]
                .as_array()
                .unwrap()
                .iter()
                .any(|capability| capability == "boards.v1")
        );

        for (id, method, params) in [
            (3, rpc_method::BOARDS_THREADS, json!({})),
            (4, rpc_method::BOARDS_THREAD, json!({})),
            (5, rpc_method::BOARDS_POST, json!({})),
            (
                6,
                rpc_method::BOARDS_POST,
                json!({"parentId":"board-caller", "clientKey":"key", "authorId":"forged"}),
            ),
        ] {
            let response = rpc(
                &mut client,
                json!({"jsonrpc":"2.0", "id":id, "method":method, "params":params}),
            )
            .await;
            assert_eq!(response.error.unwrap().code, RpcError::INVALID_PARAMS);
        }

        drop(client);
        server.await.unwrap();
    }

    #[test]
    fn unbound_agent_clients_do_not_get_owner_placement_or_cleanup_authority() {
        use crate::daemon::test_support::scratch_daemon;
        let (_temp, d) = scratch_daemon();
        for client in ["bridge", "mcp"] {
            let error = hello(
                &d,
                json!({"client": client, "protocolVersion": PROTOCOL_VERSION}),
            )
            .unwrap_err();
            assert_eq!(error.code, RpcError::REFUSED);
            assert!(error.message.contains("bind an agent id"));
        }
        assert!(
            hello(
                &d,
                json!({"client": "cli", "protocolVersion": PROTOCOL_VERSION})
            )
            .is_ok()
        );
    }

    #[test]
    fn review_access_requires_an_unbound_cli_or_tui_from_hello() {
        let agent = AgentId::from("bound-agent");
        for client in [ClientKind::Cli, ClientKind::Tui] {
            assert!(authorize_review(Some(client), None).is_ok());
            assert_eq!(
                authorize_review(Some(client), Some(&agent))
                    .unwrap_err()
                    .code,
                RpcError::REFUSED
            );
        }
        for client in [ClientKind::Bridge, ClientKind::Mcp] {
            assert_eq!(
                authorize_review(Some(client), None).unwrap_err().code,
                RpcError::REFUSED
            );
        }
        assert_eq!(
            authorize_review(None, None).unwrap_err().code,
            RpcError::REFUSED
        );
    }

    #[test]
    fn lead_review_is_bridge_only_and_requires_a_bound_identity() {
        let agent = AgentId::from("bound-agent");
        assert!(authorize_lead_review(Some(ClientKind::Bridge), Some(&agent)).is_ok());
        for (client, caller) in [
            (Some(ClientKind::Bridge), None),
            (Some(ClientKind::Cli), Some(&agent)),
            (Some(ClientKind::Tui), None),
            (Some(ClientKind::Mcp), Some(&agent)),
            (None, Some(&agent)),
        ] {
            assert_eq!(
                authorize_lead_review(client, caller).unwrap_err().code,
                RpcError::REFUSED
            );
        }
    }

    #[test]
    fn managed_handoff_blocks_retained_and_unsettled_workspace_artifacts_only() {
        use crate::registry::WorkspaceState;
        use demi_protocol::ids::WorkspaceId;
        use std::path::PathBuf;

        fn row(path: PathBuf, state: WorkspaceState) -> WorkspaceRecord {
            WorkspaceRecord {
                id: WorkspaceId::from("01arz3ndektsv4rrffq69g5fav"),
                repo_root: PathBuf::from("/some/repo"),
                path,
                jj_name: "demi-reused-name".into(),
                base: "trunk()".into(),
                base_commit: None,
                colocated: None,
                source_root: None,
                creator_id: None,
                project_lead_id: Some(AgentId::from("01ARZ3NDEKTSV4RRFFQ69G5FAV")),
                owned: true,
                state,
            }
        }

        let temp = tempfile::tempdir().unwrap();
        let missing = temp.path().join("missing");
        assert_eq!(
            descendant_workspace_artifact_reason(&row(missing.clone(), WorkspaceState::Forgotten)),
            None,
            "a reused jj name elsewhere is not evidence about this missing old path"
        );
        assert_eq!(
            descendant_workspace_artifact_reason(&row(missing.clone(), WorkspaceState::Failed)),
            None,
            "failed never-provisioned intents do not block"
        );
        assert_eq!(
            descendant_workspace_artifact_reason(&row(missing.clone(), WorkspaceState::Active)),
            Some("unsettled workspace intent")
        );
        assert_eq!(
            descendant_workspace_artifact_reason(&row(missing.clone(), WorkspaceState::Creating)),
            Some("unsettled workspace intent")
        );
        std::fs::create_dir(&missing).unwrap();
        assert_eq!(
            descendant_workspace_artifact_reason(&row(missing, WorkspaceState::Forgotten)),
            Some("retained workspace directory")
        );
    }

    #[test]
    fn managed_lead_context_accepts_xdg_aliases_and_ignores_recycled_names() {
        use crate::daemon::test_support::{record, scratch_daemon};
        use crate::registry::WorkspaceState;
        use demi_protocol::ids::WorkspaceId;
        use std::os::unix::fs::{PermissionsExt, symlink};

        let (temp, mut d) = scratch_daemon();
        let d = Arc::get_mut(&mut d).unwrap();
        let real_data = temp.path().join("real-data");
        std::fs::create_dir(&real_data).unwrap();
        let data_alias = temp.path().join("data-alias");
        symlink(&real_data, &data_alias).unwrap();
        d.cfg.paths.data = data_alias;
        let lead_path = d.cfg.paths.workspaces().join("repo/lead");
        std::fs::create_dir_all(lead_path.join(".jj/repo")).unwrap();
        let actual_lead_path = std::fs::canonicalize(&lead_path).unwrap();
        let other_repo = temp.path().join("other-repo");
        let other_path = temp.path().join("other-workspace");
        std::fs::create_dir(&other_path).unwrap();

        let fake = temp.path().join("fake-jj");
        std::fs::write(
            &fake,
            r##"#!/bin/sh
case " $* " in
  *" root --ignore-working-copy "*) printf '%s\n' "$FAKE_ROOT"; exit 0 ;;
  *" git root "*) printf '%s/.git\n' "$FAKE_ROOT"; exit 0 ;;
  *" workspace list "*)
    case "$*" in
      *"if(current_workspace"*) printf '%s\n' "$FAKE_NAME" ;;
      *"root.absolute()"*) printf '%s\t%s\n%s\t%s\n' "$FAKE_NAME" "$FAKE_ROOT" "$FAKE_OTHER_NAME" "$FAKE_OTHER_ROOT" ;;
      *) printf '%s\n%s\n' "$FAKE_NAME" "$FAKE_OTHER_NAME" ;;
    esac
    exit 0 ;;
  *) printf 'unexpected fake jj invocation: %s\n' "$*" >&2; exit 2 ;;
esac
"##,
        )
        .unwrap();
        let mut permissions = std::fs::metadata(&fake).unwrap().permissions();
        permissions.set_mode(0o700);
        std::fs::set_permissions(&fake, permissions).unwrap();
        d.cfg.jj = crate::workspace::Jj {
            program: fake,
            env: vec![
                (
                    "FAKE_ROOT".into(),
                    actual_lead_path.to_string_lossy().into_owned(),
                ),
                ("FAKE_NAME".into(), "demi-project-lead".into()),
                ("FAKE_OTHER_NAME".into(), "demi-reused".into()),
                (
                    "FAKE_OTHER_ROOT".into(),
                    other_path.to_string_lossy().into_owned(),
                ),
            ],
        };

        let lead_id = AgentId::from("01ARZ3NDEKTSV4RRFFQ69G5FAV");
        let other_id = AgentId::from("01ARZ3NDEKTSV4RRFFQ69G5FAW");
        let lead_workspace_id = WorkspaceId::from("01arz3ndektsv4rrffq69g5fav");
        let forgotten_workspace_id = WorkspaceId::from("01arz3ndektsv4rrffq69g5faw");
        let other_workspace_id = WorkspaceId::from("01arz3ndektsv4rrffq69g5fax");
        let mut lead = record(lead_id.clone());
        lead.name = "project-lead".into();
        lead.cwd = lead_path.clone();
        lead.spec.cwd = lead_path.clone();
        lead.workspace_id = Some(lead_workspace_id.clone());
        let other = record(other_id.clone());
        d.reg.insert_agent(&lead).unwrap();
        d.reg.insert_agent(&other).unwrap();
        let lead_workspace = WorkspaceRecord {
            id: lead_workspace_id,
            repo_root: actual_lead_path.clone(),
            path: lead_path,
            jj_name: "demi-project-lead".into(),
            base: "trunk()".into(),
            base_commit: Some("1111111111111111111111111111111111111111".into()),
            colocated: Some(false),
            source_root: Some(actual_lead_path.clone()),
            creator_id: Some(lead_id.clone()),
            project_lead_id: Some(lead_id.clone()),
            owned: true,
            state: WorkspaceState::Active,
        };
        let forgotten = WorkspaceRecord {
            id: forgotten_workspace_id,
            repo_root: other_repo,
            path: temp.path().join("removed-cross-repo-child"),
            jj_name: "demi-reused".into(),
            base: "trunk()".into(),
            base_commit: Some("1111111111111111111111111111111111111111".into()),
            colocated: Some(false),
            source_root: None,
            creator_id: Some(lead_id.clone()),
            project_lead_id: Some(lead_id.clone()),
            owned: true,
            state: WorkspaceState::Forgotten,
        };
        let unrelated = WorkspaceRecord {
            id: other_workspace_id,
            repo_root: actual_lead_path.clone(),
            path: other_path,
            jj_name: "demi-reused".into(),
            base: "trunk()".into(),
            base_commit: None,
            colocated: Some(false),
            source_root: None,
            creator_id: Some(other_id.clone()),
            project_lead_id: Some(other_id),
            owned: true,
            state: WorkspaceState::Active,
        };
        d.reg.insert_workspace(&lead_workspace).unwrap();
        d.reg.insert_workspace(&forgotten).unwrap();
        d.reg.insert_workspace(&unrelated).unwrap();
        d.reg
            .set_workspace_created(
                &lead_workspace.id,
                "1111111111111111111111111111111111111111",
                false,
            )
            .unwrap();

        let (managed, verified_at) = managed_lead_review_context(d, &lead_id).unwrap();
        assert!(verified_at.0 > 0);
        assert_eq!(
            managed.workspace_root,
            actual_lead_path.to_string_lossy().into_owned()
        );
        assert_eq!(managed.workspace_name, "demi-project-lead");
        assert_eq!(
            managed.pinned_base,
            "1111111111111111111111111111111111111111"
        );
    }

    #[test]
    fn required_agent_authorization_keeps_lookup_order_and_caller_policies() {
        use crate::daemon::test_support::{director_record, record, scratch_daemon};

        let (_temp, d) = scratch_daemon();
        let director = director_record("director".into());
        let mut parent = record("parent".into());
        parent.parent_id = Some(director.id.clone());
        let mut caller = record("caller".into());
        caller.parent_id = Some(parent.id.clone());
        let mut child = record("child".into());
        child.parent_id = Some(caller.id.clone());
        let unrelated = record("unrelated".into());
        for rec in [&director, &parent, &caller, &child, &unrelated] {
            d.reg.insert_agent(rec).unwrap();
        }
        let missing = AgentId("missing".into());
        let wait_on = |ids| WaitParams {
            ids: Some(ids),
            timeout_ms: Some(0),
        };
        let check = |result: std::result::Result<(), RpcError>, expected: &str| {
            let error = result.unwrap_err();
            assert_eq!(error.code, RpcError::REFUSED);
            assert_eq!(error.message, expected);
        };
        for caller_id in [None, Some(&caller.id), Some(&director.id), Some(&missing)] {
            check(
                authorize_wait(&d, caller_id, &wait_on(vec![missing.clone()])),
                "unknown agent missing",
            );
        }
        // The owner bypasses target authorization itself, but not wait's
        // explicit existence checks. A missing target precedes self/caller checks.
        assert!(authorize_target(&d, None, &missing, "send to", true).is_ok());
        check(
            authorize_target(&d, Some(&missing), &missing, "send to", true),
            "unknown agent missing",
        );
        check(
            authorize_target(&d, Some(&missing), &child.id, "send to", true),
            "unknown caller agent missing",
        );
        check(
            authorize_wait(&d, Some(&caller.id), &wait_on(vec![caller.id.clone()])),
            "an agent cannot wait on itself; caller is your own id (your parent is in your `agents` row)",
        );
        check(
            authorize_wait(
                &d,
                Some(&caller.id),
                &wait_on(vec![unrelated.id.clone(), missing.clone()]),
            ),
            "unrelated is outside your reach: an agent may wait on only its own descendants",
        );
        check(
            authorize_wait(
                &d,
                Some(&caller.id),
                &wait_on(vec![child.id.clone(), missing]),
            ),
            "unknown agent missing",
        );
        assert!(authorize_target(&d, Some(&caller.id), &parent.id, "send to", true).is_ok());
        check(
            authorize_wait(&d, Some(&caller.id), &wait_on(vec![parent.id.clone()])),
            "parent is outside your reach: an agent may wait on only its own descendants",
        );
        for caller_id in [None, Some(&caller.id), Some(&director.id)] {
            assert!(authorize_wait(&d, caller_id, &wait_on(vec![child.id.clone()])).is_ok());
        }
        assert!(authorize_wait(&d, Some(&caller.id), &wait_on(vec![])).is_ok());
        for rec in [&director, &parent, &caller, &child, &unrelated] {
            assert!(
                d.existing_handle(&rec.id).is_none(),
                "validation is read-only"
            );
        }
    }

    #[test]
    fn removal_and_forget_authority_follows_workspace_creator_and_actor_tree() {
        use crate::daemon::test_support::{director_record, record, scratch_daemon};
        use crate::registry::{WorkspaceRecord, WorkspaceState};
        use demi_protocol::history::RemoveWorkspace;
        use demi_protocol::ids::WorkspaceId;
        use std::path::PathBuf;

        let (_temp, d) = scratch_daemon();
        let director = director_record(AgentId::from("director"));
        let mut lead = record(AgentId::from("lead"));
        lead.parent_id = Some(director.id.clone());
        let mut child = record(AgentId::from("child"));
        child.parent_id = Some(lead.id.clone());
        let mut joined = record(AgentId::from("joined"));
        joined.parent_id = Some(lead.id.clone());
        let mut nested = record(AgentId::from("nested"));
        nested.parent_id = Some(joined.id.clone());
        let independent = WorkspaceRecord {
            id: WorkspaceId::from("child-workspace"),
            repo_root: PathBuf::from("/repo"),
            path: PathBuf::from("/managed/child-workspace"),
            jj_name: "demi-child".into(),
            base: "trunk()".into(),
            base_commit: Some("a".repeat(40)),
            colocated: Some(false),
            source_root: Some(PathBuf::from("/repo")),
            creator_id: Some(child.id.clone()),
            project_lead_id: Some(lead.id.clone()),
            owned: true,
            state: WorkspaceState::Active,
        };
        let lead_workspace = WorkspaceRecord {
            id: WorkspaceId::from("lead-workspace"),
            path: PathBuf::from("/managed/lead-workspace"),
            jj_name: "demi-lead".into(),
            creator_id: Some(lead.id.clone()),
            project_lead_id: Some(lead.id.clone()),
            ..independent.clone()
        };
        child.workspace_id = Some(independent.id.clone());
        lead.workspace_id = Some(lead_workspace.id.clone());
        joined.workspace_id = Some(lead_workspace.id.clone());
        nested.workspace_id = Some(lead_workspace.id.clone());
        for rec in [&director, &lead, &child, &joined, &nested] {
            d.reg.insert_agent(rec).unwrap();
        }
        d.reg.insert_workspace(&independent).unwrap();
        d.reg.insert_workspace(&lead_workspace).unwrap();

        let lead_client = Some(ClientKind::Bridge);
        assert!(is_in_subtree(&d, &lead.id, &child.id, false).unwrap());
        assert!(
            authorize_remove_workspace(
                &d,
                lead_client,
                Some(&lead.id),
                &child,
                RemoveWorkspace::Forget
            )
            .is_ok()
        );
        for choice in [RemoveWorkspace::Keep, RemoveWorkspace::ForgetKeepDir] {
            assert!(
                authorize_remove_workspace(&d, lead_client, Some(&lead.id), &child, choice)
                    .is_err()
            );
        }
        assert!(
            authorize_remove_workspace(
                &d,
                lead_client,
                Some(&lead.id),
                &joined,
                RemoveWorkspace::Keep
            )
            .is_ok()
        );
        assert!(
            authorize_remove_workspace(
                &d,
                lead_client,
                Some(&lead.id),
                &joined,
                RemoveWorkspace::Forget
            )
            .unwrap_err()
            .message
            .contains("joined-agent removal")
        );
        assert!(
            authorize_remove_workspace(
                &d,
                Some(ClientKind::Bridge),
                Some(&joined.id),
                &nested,
                RemoveWorkspace::Keep
            )
            .is_ok(),
            "a scoped parent may reap a joined child without disposing the grandparent's workspace"
        );

        assert!(
            authorize_workspace_forget(
                &d,
                Some(ClientKind::Bridge),
                Some(&lead.id),
                &child,
                &independent,
                true
            )
            .is_ok()
        );
        assert!(
            authorize_workspace_forget(
                &d,
                Some(ClientKind::Bridge),
                Some(&lead.id),
                &child,
                &independent,
                false
            )
            .unwrap_err()
            .message
            .contains("delete_dir=true")
        );
        assert!(
            authorize_workspace_forget(
                &d,
                Some(ClientKind::Bridge),
                Some(&lead.id),
                &joined,
                &lead_workspace,
                true
            )
            .unwrap_err()
            .message
            .contains("did not create")
        );
        assert!(
            authorize_workspace_forget(
                &d,
                Some(ClientKind::Bridge),
                Some(&joined.id),
                &child,
                &independent,
                true
            )
            .unwrap_err()
            .message
            .contains("requires owner CLI/TUI or its project lead")
        );
        assert!(
            authorize_remove_workspace(
                &d,
                Some(ClientKind::Cli),
                None,
                &child,
                RemoveWorkspace::Keep
            )
            .is_err()
        );
        assert!(
            authorize_remove_workspace(
                &d,
                Some(ClientKind::Cli),
                None,
                &child,
                RemoveWorkspace::ForgetKeepDir
            )
            .is_err()
        );
        assert!(
            authorize_remove_workspace(
                &d,
                Some(ClientKind::Cli),
                None,
                &child,
                RemoveWorkspace::Forget
            )
            .is_ok()
        );
        assert!(
            authorize_remove_workspace(
                &d,
                Some(ClientKind::Cli),
                None,
                &joined,
                RemoveWorkspace::Forget
            )
            .is_err()
        );
        assert!(
            authorize_remove_workspace(
                &d,
                Some(ClientKind::Cli),
                None,
                &joined,
                RemoveWorkspace::Keep
            )
            .is_ok()
        );
        d.reg
            .set_workspace_state(&lead_workspace.id, WorkspaceState::Forgotten)
            .unwrap();
        assert!(
            authorize_remove_workspace(
                &d,
                Some(ClientKind::Cli),
                None,
                &joined,
                RemoveWorkspace::Forget
            )
            .is_err()
        );
        assert!(
            authorize_remove_workspace(
                &d,
                Some(ClientKind::Cli),
                None,
                &lead,
                RemoveWorkspace::Keep
            )
            .is_ok()
        );
        assert!(
            authorize_workspace_forget(
                &d,
                Some(ClientKind::Cli),
                None,
                &joined,
                &lead_workspace,
                true
            )
            .unwrap_err()
            .message
            .contains("did not create")
        );
        let mut legacy = record(AgentId::from("ABCDEF"));
        legacy.spec.workspace = Some(demi_protocol::agent::WorkspaceReq::Isolated { base: None });
        let legacy_workspace = WorkspaceRecord {
            id: WorkspaceId::from("abcdef"),
            creator_id: None,
            project_lead_id: None,
            ..independent.clone()
        };
        legacy.workspace_id = Some(legacy_workspace.id.clone());
        d.reg.insert_workspace(&legacy_workspace).unwrap();
        assert!(
            authorize_workspace_forget(
                &d,
                Some(ClientKind::Cli),
                None,
                &legacy,
                &legacy_workspace,
                true
            )
            .is_ok()
        );
        assert!(
            authorize_remove_workspace(
                &d,
                Some(ClientKind::Cli),
                None,
                &legacy,
                RemoveWorkspace::Forget
            )
            .is_ok()
        );
        let mut ambiguous_legacy = legacy.clone();
        let ambiguous_workspace = WorkspaceRecord {
            id: WorkspaceId::from("legacy-other"),
            ..legacy_workspace.clone()
        };
        ambiguous_legacy.workspace_id = Some(ambiguous_workspace.id.clone());
        d.reg.insert_workspace(&ambiguous_workspace).unwrap();
        assert!(
            authorize_workspace_forget(
                &d,
                Some(ClientKind::Cli),
                None,
                &ambiguous_legacy,
                &ambiguous_workspace,
                true
            )
            .is_err()
        );
        assert!(
            authorize_remove_workspace(
                &d,
                Some(ClientKind::Cli),
                None,
                &ambiguous_legacy,
                RemoveWorkspace::Forget
            )
            .is_err()
        );
        assert!(is_owner_client(Some(ClientKind::Cli), None));
        assert!(is_owner_client(Some(ClientKind::Tui), None));
        assert!(!is_owner_client(Some(ClientKind::Bridge), None));
        assert!(!is_owner_client(Some(ClientKind::Mcp), None));
        assert!(!is_owner_client(Some(ClientKind::Cli), Some(&lead.id)));
    }

    #[test]
    fn director_combined_cleanup_requires_its_own_direct_isolated_creator() {
        use crate::daemon::test_support::{director_record, record, scratch_daemon};
        use crate::registry::WorkspaceState;
        use demi_protocol::agent::WorkspaceReq;
        use demi_protocol::ids::WorkspaceId;
        use std::path::PathBuf;

        let (_temp, d) = scratch_daemon();
        let director = director_record("director".into());
        let peer = director_record("peer".into());
        let mut worker = record("worker".into());
        worker.parent_id = Some(director.id.clone());
        // Model peer roots without depending on any multi-director UI or RPC.
        for rec in [&director, &peer, &worker] {
            d.reg.insert_agent(rec).unwrap();
        }
        for (name, caller, parent, isolated, owned, has_placement, allowed) in [
            ("own", &director, &director, true, true, true, true),
            ("peer-own", &peer, &peer, true, true, true, true),
            ("other-root", &director, &peer, true, true, true, false),
            ("nested", &director, &worker, true, true, true, false),
            ("worker-parent", &worker, &worker, true, true, true, false),
            (
                "not-isolated",
                &director,
                &director,
                false,
                true,
                true,
                false,
            ),
            ("unowned", &director, &director, true, false, true, false),
            ("legacy", &director, &director, true, true, false, false),
        ] {
            let mut target = record(name.into());
            target.parent_id = Some(parent.id.clone());
            let id = WorkspaceId::from(name);
            target.workspace_id = Some(id.clone());
            target.spec.workspace = Some(if isolated {
                WorkspaceReq::Isolated { base: None }
            } else {
                WorkspaceReq::Join {
                    workspace_id: id.clone(),
                }
            });
            d.reg.insert_agent(&target).unwrap();
            d.reg
                .insert_workspace(&WorkspaceRecord {
                    id: id.clone(),
                    repo_root: PathBuf::from("/repo"),
                    path: PathBuf::from("/managed").join(name),
                    jj_name: format!("demi-{name}"),
                    base: "trunk()".into(),
                    base_commit: Some("a".repeat(40)),
                    colocated: Some(false),
                    source_root: has_placement.then(|| PathBuf::from("/repo")),
                    creator_id: has_placement.then(|| target.id.clone()),
                    project_lead_id: has_placement.then(|| target.id.clone()),
                    owned: false,
                    state: WorkspaceState::Creating,
                })
                .unwrap();
            if owned {
                d.reg
                    .set_workspace_created(&id, &"a".repeat(40), false)
                    .unwrap();
            }
            for choice in [
                RemoveWorkspace::Forget,
                RemoveWorkspace::ForgetKeepDir,
                RemoveWorkspace::Keep,
            ] {
                assert_eq!(
                    authorize_remove_workspace(
                        &d,
                        Some(ClientKind::Bridge),
                        Some(&caller.id),
                        &target,
                        choice,
                    )
                    .is_ok(),
                    allowed && choice == RemoveWorkspace::Forget,
                    "{name}: {choice:?}"
                );
            }
        }
    }

    #[test]
    fn attach_release_refusals_keep_messages_and_have_distinct_codes() {
        let cases = [
            (
                AttachReleaseError::NoActiveLease,
                RpcError::ATTACH_NO_ACTIVE_LEASE,
                "no active attach lease",
            ),
            (
                AttachReleaseError::TooLate,
                RpcError::ATTACH_TOO_LATE,
                "too late to cancel: the turn settled and the handoff is under way",
            ),
            (
                AttachReleaseError::SessionLocked {
                    agent: "scout".into(),
                },
                RpcError::ATTACH_SESSION_LOCKED,
                "a harness still holds the agent's session lock; if Pi is attached, quit it from `demi attach scout`, otherwise the handoff is still finishing: retry in a moment",
            ),
            (
                AttachReleaseError::ZmxSessionLive {
                    session: "demi-A-L".into(),
                },
                RpcError::ATTACH_ZMX_SESSION_LIVE,
                "zmx session demi-A-L is live; attach and quit Pi first",
            ),
            (
                AttachReleaseError::LeaseLost,
                RpcError::REFUSED,
                "lease lost",
            ),
        ];
        let mut codes = std::collections::HashSet::new();
        for (refusal, expected_code, expected_message) in cases {
            let error = refusal.into_rpc();
            assert_eq!(error.code, expected_code);
            assert_eq!(error.message, expected_message);
            if expected_code != RpcError::REFUSED {
                assert!(codes.insert(error.code), "duplicate attach code");
            }
        }
    }
}
