//! The JSON-RPC server on `demid.sock` (DESIGN §5). Same user only: the
//! peer uid must match. `hello` must come first and match the protocol
//! version.

use std::collections::HashMap;
use std::sync::Arc;

use demi_protocol::PROTOCOL_VERSION;
use demi_protocol::agent::{Lifecycle, Role, SpawnSpec};
use demi_protocol::attach::{AttachBeginParams, AttachEndParams};
use demi_protocol::control::{
    AgentControlParams, CommandAction, CommandSource, CompactParams, ConfigureParams,
};
use demi_protocol::daemon::{
    AgentDetail, ClientKind, DaemonInfo, DaemonStatus, Hello, IdParams, InterruptResult,
    Notification, RequestsListParams, RespondParams, RpcError, RpcRequest, RpcResponse, SendParams,
    StopParams, SubscribeParams, TuiPresenceParams,
};
use demi_protocol::daemon::{method as rpc_method, notification};
use demi_protocol::delivery::{
    DeliveriesClaim, DeliveryAckParams, ResultParams, WaitParams, WaitResult,
};
use demi_protocol::history::{RemoveParams, TranscriptParams};
use demi_protocol::ids::{AgentId, Cursor};
use demi_protocol::interaction::RequestsAckParams;
use demi_protocol::mcp::McpCatalogParams;
use demi_protocol::meta::Origin;
use demi_protocol::workspace::{ForgetWorkspaceParams, ForgetWorkspaceResult, WorkspaceParams};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{broadcast, mpsc, oneshot};

use crate::agent::{AttachReleaseError, Cmd};
use crate::daemon::Daemon;
use crate::registry::{AgentRecord, DeliveryState, RequestState, WorkspaceRecord};

const ACCEPT_BACKOFF: std::time::Duration = std::time::Duration::from_millis(100);
const SHUTDOWN_REPLY_FLUSH: std::time::Duration = std::time::Duration::from_millis(50);

type RpcResult = std::result::Result<Value, RpcError>;

fn refused(e: impl Into<String>) -> RpcError {
    RpcError::new(RpcError::REFUSED, e)
}

fn agent(d: &Daemon, id: &AgentId) -> std::result::Result<AgentRecord, RpcError> {
    d.reg.require_agent(id).map_err(refused)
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
    let mut tui_registration = None;
    let mut tasks = Vec::new();
    let mut registration = None;
    let (bridge_tx, mut bridge_rx) = mpsc::unbounded_channel::<crate::delivery::BridgeBatch>();
    let mut bridge_acks = Vec::<crate::delivery::BridgeBatch>::new();
    loop {
        // read_until is cancellation-safe but preserves partial bytes in buf.
        tokio::select! {
            read = r.read_until(b'\n', &mut buf) => match read { Ok(0) | Err(_) => break, Ok(_) => {} },
            Some(batch) = bridge_rx.recv() => {
                let push = match &batch {
                    crate::delivery::BridgeBatch::Deliveries { deliveries, .. } =>
                        json!({"jsonrpc":"2.0", "method":notification::DELIVERIES_CLAIM, "params": DeliveriesClaim { deliveries: deliveries.clone() }}),
                    crate::delivery::BridgeBatch::Requests { requests, .. } =>
                        json!({"jsonrpc":"2.0", "method":notification::REQUESTS_CLAIM, "params": demi_protocol::interaction::RequestsClaim { requests: requests.clone() }}),
                };
                if out.send(push.to_string().into()).await.is_err() { break }
                bridge_acks.push(batch);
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
                        Ok((result, identity, kind, desktop_environment)) => {
                            greeted = true;
                            caller_id = identity.clone();
                            match kind {
                                ClientKind::Tui => {
                                    d.notifications.capture_first_tui_environment(
                                        desktop_environment.unwrap_or_default(),
                                    );
                                    tui_registration = Some(d.notifications.register_tui());
                                }
                                ClientKind::Bridge | ClientKind::Cli | ClientKind::Mcp => {}
                            }
                            if kind == ClientKind::Bridge
                                && let Some(agent) = &caller_id
                            {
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
                            Ok(result)
                        }
                        Err(error) => Err(error),
                    }
                };
                if let Some(id) = id {
                    let _ = out.send(response(id, r).into()).await;
                }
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
                if let Some(id) = id {
                    let _ = out.send(response(id, result).into()).await;
                }
            }
            rpc_method::DAEMON_SHUTDOWN => {
                if let Some(id) = id {
                    let _ = out.send(response(id, Ok(json!({}))).into()).await;
                }
                // Let the reply go out; shims and agents keep running.
                tokio::time::sleep(SHUTDOWN_REPLY_FLUSH).await;
                d.push.shutdown().await;
                let _ = std::fs::remove_file(d.cfg.paths.socket());
                std::process::exit(0);
            }
            rpc_method::EVENTS_SUBSCRIBE => {
                let p = params::<SubscribeParams>(req.params);
                // Subscribed before the reply: whatever a client reads after
                // it (lists, transcripts) is followed by every later change.
                let rx = d.bus.subscribe();
                let ok = p.as_ref().map(|_| json!({})).map_err(Clone::clone);
                if let Some(id) = id {
                    let _ = out.send(response(id, ok).into()).await;
                }
                if let Ok(p) = p {
                    tasks.push(tokio::spawn(forward(d.clone(), p, rx, out.clone())));
                }
            }
            rpc_method::DELIVERIES_ACK => {
                let result = params::<DeliveryAckParams>(req.params).and_then(|p| {
                    if registration.is_none() {
                        return Err(refused("only a live bridge may acknowledge deliveries"));
                    }
                    if !crate::delivery::acknowledge_bridge_batch(
                        &mut bridge_acks,
                        crate::delivery::BridgeAck::Deliveries(&p.ids),
                    ) {
                        return Err(refused("unknown delivery batch"));
                    }
                    Ok(json!({}))
                });
                if let Some(id) = id {
                    let _ = out.send(response(id, result).into()).await;
                }
            }
            rpc_method::REQUESTS_ACK => {
                let result = params::<RequestsAckParams>(req.params).and_then(|p| {
                    if registration.is_none() {
                        return Err(refused("only a live bridge may acknowledge requests"));
                    }
                    if !crate::delivery::acknowledge_bridge_batch(
                        &mut bridge_acks,
                        crate::delivery::BridgeAck::Requests(&p.ids),
                    ) {
                        return Err(refused("unknown request batch"));
                    }
                    Ok(json!({}))
                });
                if let Some(id) = id {
                    let _ = out.send(response(id, result).into()).await;
                }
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
                let (d, out, caller_id) = (d.clone(), out.clone(), caller_id.clone());
                tasks.push(tokio::spawn(async move {
                    let r = call(&d, &req.method, req.params, caller_id).await;
                    if let Some(id) = id {
                        let _ = out.send(response(id, r).into()).await;
                    }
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
            Notification::Lagged
            | Notification::DeliveriesClaim(_)
            | Notification::RequestsClaim(_) => false,
        };
        if forward && !send(&n) {
            return;
        }
    }
}

/// Sends a command to an agent's actor and waits for its answer.
async fn ask<T>(
    d: &Arc<Daemon>,
    id: &AgentId,
    make: impl FnOnce(oneshot::Sender<crate::util::Result<T>>) -> Cmd,
) -> std::result::Result<T, RpcError> {
    let h = d.handle(id).map_err(refused)?;
    let (tx, rx) = oneshot::channel();
    h.tx.send(make(tx))
        .map_err(|_| refused("agent task ended"))?;
    rx.await
        .map_err(|_| refused("agent task ended"))?
        .map_err(refused)
}

async fn ask_attach_release(
    d: &Arc<Daemon>,
    id: &AgentId,
) -> std::result::Result<demi_protocol::attach::AttachStatus, RpcError> {
    let h = d.handle(id).map_err(refused)?;
    let (tx, rx) = oneshot::channel();
    h.tx.send(Cmd::AttachRelease { reply: tx })
        .map_err(|_| refused("agent task ended"))?;
    rx.await
        .map_err(|_| refused("agent task ended"))?
        .map_err(attach_release_refusal)
}

fn attach_release_refusal(error: AttachReleaseError) -> RpcError {
    let code = match &error {
        AttachReleaseError::NoActiveLease => RpcError::ATTACH_NO_ACTIVE_LEASE,
        AttachReleaseError::TooLate => RpcError::ATTACH_TOO_LATE,
        AttachReleaseError::SessionLocked(_) => RpcError::ATTACH_SESSION_LOCKED,
        AttachReleaseError::ZmxSessionLive(_) => RpcError::ATTACH_ZMX_SESSION_LIVE,
        AttachReleaseError::Other(_) => RpcError::REFUSED,
    };
    RpcError::new(code, error.into_message())
}

fn hello(
    d: &Arc<Daemon>,
    p: Value,
) -> std::result::Result<
    (
        Value,
        Option<AgentId>,
        ClientKind,
        Option<demi_protocol::daemon::DesktopEnvironment>,
    ),
    RpcError,
> {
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
    if let Some(id) = &h.agent_id
        && d.reg.agent(id).map_err(refused)?.is_none()
    {
        return Err(refused(format!("unknown caller agent {id}")));
    }
    let result = DaemonInfo {
        daemon_version: env!("CARGO_PKG_VERSION").into(),
        protocol_version: PROTOCOL_VERSION,
        capabilities: vec!["attach.pi.zmx".into()],
        notification_settings: d.cfg.notify,
    };
    Ok((
        serde_json::to_value(result).expect("hello result serializes"),
        h.agent_id,
        h.client,
        h.desktop_environment,
    ))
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
    let current = target_agent.and_then(|agent| agent.parent_id);
    crate::delivery::has_ancestor(current, root, |id| {
        Ok(d.reg
            .agent(id)
            .map_err(refused)?
            .and_then(|agent| agent.parent_id))
    })
}

/// What an identity-bound caller may do to `target` (DESIGN §5 "Agent
/// reach"). The owner (no identity) reaches every agent. No agent may target
/// itself. The director reaches every other agent; any other agent reaches
/// its own descendants and, for sends only (`parent_ok`), its parent: a
/// worker may message its parent but never stop or interrupt it (owner,
/// 2026-11-05).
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
    let caller = d
        .reg
        .agent(caller_id)
        .map_err(refused)?
        .ok_or_else(|| refused(format!("unknown caller agent {caller_id}")))?;
    if caller.role == Role::Director {
        return Ok(());
    }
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

/// An agent waits only on others (never itself); a non-director agent only
/// on its own descendants. `agents.result` stays readable for any agent.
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
    let caller = d
        .reg
        .agent(caller_id)
        .map_err(refused)?
        .ok_or_else(|| refused(format!("unknown caller agent {caller_id}")))?;
    Ok(crate::delivery::format_agent_message(
        &caller.name,
        caller_id,
        &text,
    ))
}

fn caller_origin(
    d: &Arc<Daemon>,
    caller_id: Option<&AgentId>,
) -> std::result::Result<Origin, RpcError> {
    let Some(id) = caller_id else {
        return Ok(Origin::Human);
    };
    let caller = d
        .reg
        .agent(id)
        .map_err(refused)?
        .ok_or_else(|| refused(format!("unknown caller agent {id}")))?;
    Ok(if caller.role == Role::Director {
        Origin::Director
    } else {
        Origin::Agent
    })
}

async fn call(d: &Arc<Daemon>, method: &str, p: Value, caller_id: Option<AgentId>) -> RpcResult {
    match method {
        rpc_method::DAEMON_STATUS => {
            let agents = d.reg.agents().map_err(refused)?;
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
        rpc_method::DIRECTOR_ENSURE => ok(d.ensure_director().await.map_err(refused)?),
        rpc_method::DIRECTOR_NEW => {
            if caller_id.is_some() {
                return Err(refused("only the owner can replace the global director"));
            }
            ok(d.new_director().await.map_err(refused)?)
        }
        rpc_method::AGENTS_LIST => {
            let rows: crate::util::Result<Vec<_>> = d
                .reg
                .agents()
                .map_err(refused)?
                .iter()
                .map(|a| d.reg.row(a))
                .collect();
            ok(rows.map_err(refused)?)
        }
        rpc_method::MCP_CATALOG => {
            let p: McpCatalogParams = params(p)?;
            ok(crate::mcp::catalog(&d.cfg.pi_agent_dir, &p.cwd).map_err(refused)?)
        }
        rpc_method::AGENTS_GET => {
            let p: IdParams = params(p)?;
            let rec = agent(d, &p.id)?;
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
            agent(d, &p.id)?;
            ok(d.reg.result(&p.id, p.full).map_err(refused)?)
        }
        rpc_method::AGENTS_COMMANDS => {
            let p: IdParams = params(p)?;
            ok(ask(d, &p.id, |reply| Cmd::Commands { reply }).await?)
        }
        rpc_method::AGENTS_COMPACT => {
            let p: CompactParams = params(p)?;
            ok(ask(d, &p.id, |reply| Cmd::Compact {
                instructions: p.instructions,
                reply,
            })
            .await?)
        }
        rpc_method::AGENTS_CONFIGURE => {
            let p: ConfigureParams = params(p)?;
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
            ok(ask(d, &p.id, |reply| Cmd::Models { reply }).await?)
        }
        rpc_method::AGENTS_CONTROL => {
            let p: AgentControlParams = params(p)?;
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
            // The native `remove` tool: the director may remove any stopped
            // worker, another agent only its own descendants.
            if let Some(caller) = caller_id.as_ref()
                && caller_origin(d, Some(caller))? != Origin::Director
                && !is_in_subtree(d, caller, &p.id, false)?
            {
                return Err(refused(format!(
                    "agent {} is not in your subtree; only the director or an ancestor can remove it",
                    p.id
                )));
            }
            ok(ask(d, &p.id, |reply| Cmd::Remove {
                workspace: p.workspace,
                reply,
            })
            .await?)
        }
        rpc_method::AGENTS_RESUME => {
            let p: IdParams = params(p)?;
            ask(d, &p.id, |reply| Cmd::Resume { reply }).await?;
            ok(json!({}))
        }
        rpc_method::WORKSPACES_DIFF => {
            let p: WorkspaceParams = params(p)?;
            let (agent, workspace) = agent_workspace(d, &p.id)?;
            let workspace_id = workspace.id.clone();
            if !workspace.state.is_active() {
                return Err(refused(format!("workspace is {}", workspace.state)));
            }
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
            let (_, workspace) = agent_workspace(d, &p.id)?;
            let forgot = d
                .forget_workspace(&workspace, p.delete_dir, None)
                .await
                .map_err(refused)?;
            ok(ForgetWorkspaceResult {
                path: workspace.path,
                directory_deleted: p.delete_dir,
                kept_edits: forgot.kept_edits,
                cache_warning: forgot.cache_warning,
            })
        }
        rpc_method::ATTACH_BEGIN => {
            let p: AttachBeginParams = params(p)?;
            ok(ask(d, &p.id, |reply| Cmd::AttachBegin {
                force: p.force,
                reply,
            })
            .await?)
        }
        rpc_method::ATTACH_END => {
            let p: AttachEndParams = params(p)?;
            ok(ask(d, &p.id, |reply| Cmd::AttachEnd {
                lease_id: p.lease_id,
                reply,
            })
            .await?)
        }
        rpc_method::ATTACH_RELEASE => {
            let p: IdParams = params(p)?;
            ok(ask_attach_release(d, &p.id).await?)
        }
        rpc_method::ATTACH_STATUS => {
            let p: IdParams = params(p)?;
            agent(d, &p.id)?;
            ok(d.reg.lease(&p.id).map_err(refused)?.map(|l| l.status))
        }
        rpc_method::TRANSCRIPT_GET => {
            let p: TranscriptParams = params(p)?;
            let limit = p.limit.unwrap_or(crate::history::DEFAULT_LIMIT);
            if !(1..=crate::history::MAX_LIMIT).contains(&limit) {
                return Err(RpcError::new(
                    RpcError::INVALID_PARAMS,
                    format!(
                        "transcript limit must be between 1 and {}",
                        crate::history::MAX_LIMIT
                    ),
                ));
            }
            let rec = agent(d, &p.id)?;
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

    #[test]
    fn agent_lookup_refuses_unknown_ids_and_workspace_lookup_preserves_missing_workspace() {
        let temp = tempfile::tempdir().unwrap();
        let d = crate::daemon::test_support::daemon(temp.path());
        let missing = AgentId("missing".into());
        let error = agent(&d, &missing).unwrap_err();
        assert_eq!(error.code, RpcError::REFUSED);
        assert_eq!(error.message, "unknown agent missing");

        let rec = crate::daemon::test_support::record(AgentId("A1".into()));
        d.reg.insert_agent(&rec).unwrap();
        let error = agent_workspace(&d, &rec.id).unwrap_err();
        assert_eq!(error.code, RpcError::REFUSED);
        assert_eq!(error.message, "agent A1 has no workspace");
    }

    #[test]
    fn required_agent_authorization_keeps_lookup_order_and_caller_policies() {
        use crate::daemon::test_support::{daemon, record};

        let temp = tempfile::tempdir().unwrap();
        let d = daemon(temp.path());
        let mut director = record("director".into());
        director.role = Role::Director;
        director.spec.role = Role::Director;
        director.depth = 0;
        let parent = record("parent".into());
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
    fn required_agent_rpc_validation_preserves_registry_errors() {
        let temp = tempfile::tempdir().unwrap();
        let d = crate::daemon::test_support::daemon(temp.path());
        let rec = crate::daemon::test_support::record("broken".into());
        d.reg.insert_agent(&rec).unwrap();
        rusqlite::Connection::open(d.cfg.paths.db())
            .unwrap()
            .execute("UPDATE agents SET spec = 'not json'", [])
            .unwrap();
        let expected = d.reg.agent(&rec.id).unwrap_err();
        let wait = WaitParams {
            ids: Some(vec![rec.id.clone()]),
            timeout_ms: Some(0),
        };
        for error in [
            agent(&d, &rec.id).unwrap_err(),
            authorize_target(&d, Some(&rec.id), &rec.id, "send to", true).unwrap_err(),
            authorize_wait(&d, None, &wait).unwrap_err(),
            authorize_wait(&d, Some(&rec.id), &wait).unwrap_err(),
        ] {
            assert_eq!(error.code, RpcError::REFUSED);
            assert_eq!(error.message, expected);
        }
    }

    #[tokio::test]
    async fn workspace_routes_preserve_unknown_agent_refusal() {
        let temp = tempfile::tempdir().unwrap();
        let d = crate::daemon::test_support::daemon(temp.path());
        for (method, params) in [
            (rpc_method::WORKSPACES_DIFF, json!({"id":"missing"})),
            (rpc_method::WORKSPACES_FORGET, json!({"id":"missing"})),
            (rpc_method::AGENTS_GET, json!({"id":"missing"})),
            (rpc_method::AGENTS_RESULT, json!({"id":"missing"})),
        ] {
            let error = call(&d, method, params, None).await.unwrap_err();
            assert_eq!(error.code, RpcError::REFUSED);
            assert_eq!(error.message, "unknown agent missing");
        }

        let rec = crate::daemon::test_support::record(AgentId("A1".into()));
        d.reg.insert_agent(&rec).unwrap();
        for (method, params) in [
            (rpc_method::WORKSPACES_DIFF, json!({"id":"A1"})),
            (rpc_method::WORKSPACES_FORGET, json!({"id":"A1"})),
        ] {
            let error = call(&d, method, params, None).await.unwrap_err();
            assert_eq!(error.code, RpcError::REFUSED);
            assert_eq!(error.message, "agent A1 has no workspace");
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
                AttachReleaseError::SessionLocked("harness owns lock".into()),
                RpcError::ATTACH_SESSION_LOCKED,
                "harness owns lock",
            ),
            (
                AttachReleaseError::ZmxSessionLive("zmx session is live".into()),
                RpcError::ATTACH_ZMX_SESSION_LIVE,
                "zmx session is live",
            ),
            (
                AttachReleaseError::Other("internal refusal".into()),
                RpcError::REFUSED,
                "internal refusal",
            ),
        ];
        let mut codes = std::collections::HashSet::new();
        for (refusal, expected_code, expected_message) in cases {
            let error = attach_release_refusal(refusal);
            assert_eq!(error.code, expected_code);
            assert_eq!(error.message, expected_message);
            if expected_code != RpcError::REFUSED {
                assert!(codes.insert(error.code), "duplicate attach code");
            }
        }
    }
}
