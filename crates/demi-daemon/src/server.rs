//! The JSON-RPC server on `demid.sock` (DESIGN §5). Same user only: the
//! peer uid must match. `hello` must come first and match the protocol
//! version.

use std::collections::HashMap;
use std::sync::Arc;

use demi_protocol::PROTOCOL_VERSION;
use demi_protocol::agent::{Lifecycle, Role, SpawnSpec};
use demi_protocol::attach::{AttachBeginParams, AttachEndParams};
use demi_protocol::daemon::{
    AgentDetail, ClientKind, DaemonInfo, DaemonStatus, Hello, IdParams, InterruptResult,
    Notification, RespondParams, RpcError, RpcRequest, RpcResponse, SendParams, StopParams,
    SubscribeParams, TuiPresenceParams,
};
use demi_protocol::history::{RemoveParams, TranscriptParams};
use demi_protocol::ids::{AgentId, Cursor};
use demi_protocol::meta::Origin;
use demi_protocol::workspace::{ForgetWorkspaceParams, WorkspaceParams};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{broadcast, mpsc, oneshot};

use crate::agent::Cmd;
use crate::daemon::Daemon;

type RpcResult = std::result::Result<Value, RpcError>;

fn refused(e: impl Into<String>) -> RpcError {
    RpcError::new(RpcError::REFUSED, e)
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
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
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

async fn connection(d: Arc<Daemon>, s: UnixStream) {
    let (r, mut w) = s.into_split();
    let (out, mut rx) = mpsc::channel::<String>(OUTBOX);
    let writer = tokio::spawn(async move {
        while let Some(mut line) = rx.recv().await {
            line.push('\n');
            if w.write_all(line.as_bytes()).await.is_err() {
                break;
            }
        }
    });
    let mut r = BufReader::new(r);
    let mut buf = Vec::new();
    let mut greeted = false;
    let mut caller_id: Option<AgentId> = None;
    let mut client_kind: Option<ClientKind> = None;
    let mut tui_registration = None;
    let mut _bridge_registration = None;
    let mut tasks = Vec::new();
    loop {
        buf.clear();
        match r.read_until(b'\n', &mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let req: RpcRequest = match serde_json::from_slice(&buf) {
            Ok(r) => r,
            Err(e) => {
                let err = Err(RpcError::new(RpcError::PARSE, e.to_string()));
                let _ = out.send(response(Value::Null, err)).await;
                continue;
            }
        };
        let id = req.id.clone();
        // `daemon.shutdown` needs no hello, so `demi daemon restart` works
        // across protocol versions.
        if !greeted && req.method != "hello" && req.method != "daemon.shutdown" {
            if let Some(id) = id {
                let err = Err(RpcError::new(RpcError::VERSION, "call hello first"));
                let _ = out.send(response(id, err)).await;
            }
            continue;
        }
        match req.method.as_str() {
            "hello" => {
                let r = if greeted {
                    Err(refused("hello already completed on this connection"))
                } else {
                    match hello(&d, req.params) {
                        Ok((result, identity, kind, desktop_environment)) => {
                            greeted = true;
                            caller_id = identity.clone();
                            client_kind = Some(kind);
                            match kind {
                                ClientKind::Tui => {
                                    d.notifications.capture_first_tui_environment(
                                        desktop_environment.unwrap_or_default(),
                                    );
                                    tui_registration = Some(d.notifications.register_tui());
                                }
                                ClientKind::Bridge => {
                                    if let Some(agent) = identity {
                                        _bridge_registration =
                                            Some(d.notifications.register_bridge(agent));
                                    }
                                }
                                ClientKind::Cli | ClientKind::Mcp => {}
                            }
                            Ok(result)
                        }
                        Err(error) => Err(error),
                    }
                };
                if let Some(id) = id {
                    let _ = out.send(response(id, r)).await;
                }
            }
            "tui.presence" => {
                let result = if client_kind == Some(ClientKind::Tui) {
                    match params::<TuiPresenceParams>(req.params) {
                        Ok(presence) => {
                            if let Some(registration) = &tui_registration {
                                registration.update(presence);
                                Ok(json!({}))
                            } else {
                                Err(refused("TUI presence registration is unavailable"))
                            }
                        }
                        Err(error) => Err(error),
                    }
                } else {
                    Err(refused("only a TUI client may report focus and visibility"))
                };
                if let Some(id) = id {
                    let _ = out.send(response(id, result)).await;
                }
            }
            "daemon.shutdown" => {
                if let Some(id) = id {
                    let _ = out.send(response(id, Ok(json!({})))).await;
                }
                // Let the reply go out; shims and agents keep running.
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                let _ = std::fs::remove_file(d.cfg.paths.socket());
                std::process::exit(0);
            }
            "events.subscribe" => {
                let p = params::<SubscribeParams>(req.params);
                // Subscribed before the reply: whatever a client reads after
                // it (lists, transcripts) is followed by every later change.
                let rx = d.bus.subscribe();
                let ok = p.as_ref().map(|_| json!({})).map_err(Clone::clone);
                if let Some(id) = id {
                    let _ = out.send(response(id, ok)).await;
                }
                if let Ok(p) = p {
                    tasks.push(tokio::spawn(forward(d.clone(), p, rx, out.clone())));
                }
            }
            // Everything else runs concurrently: a slow park doesn't hold up
            // the connection's other requests. Replies carry their ids.
            _ => {
                let (d, out, caller_id) = (d.clone(), out.clone(), caller_id.clone());
                tasks.push(tokio::spawn(async move {
                    let r = call(&d, &req.method, req.params, caller_id).await;
                    if let Some(id) = id {
                        let _ = out.send(response(id, r)).await;
                    }
                }));
            }
        }
        tasks.retain(|t| !t.is_finished());
    }
    for t in tasks {
        t.abort();
    }
    drop(out);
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
    out: mpsc::Sender<String>,
) {
    let wanted = |id: &AgentId| p.ids.as_ref().is_none_or(|ids| ids.contains(id));
    // false: stop forwarding (the client is gone or too far behind).
    let send = |n: &Notification| match out.try_send(line(n)) {
        Ok(()) => true,
        Err(mpsc::error::TrySendError::Full(_)) => {
            let out = out.clone();
            tokio::spawn(async move { out.send(line(&Notification::Lagged)).await });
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
                out2.blocking_send(line(&Notification::Event(e))).is_ok()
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
                let _ = out.send(line(&Notification::Lagged)).await;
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
            // Deliveries go only to their agent's bridge (M2-05), never to
            // event subscribers.
            Notification::Lagged | Notification::DeliveriesClaim(_) => false,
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
        "daemon.status" => {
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
        "daemon.shutdown" => ok(json!({})),
        "agents.list" => {
            let rows: crate::util::Result<Vec<_>> = d
                .reg
                .agents()
                .map_err(refused)?
                .iter()
                .map(|a| d.reg.row(a))
                .collect();
            ok(rows.map_err(refused)?)
        }
        "profiles.list" => ok(d.cfg.profiles.list()),
        "agents.get" => {
            let p: IdParams = params(p)?;
            let rec = d
                .reg
                .agent(&p.id)
                .map_err(refused)?
                .ok_or_else(|| refused(format!("unknown agent {}", p.id)))?;
            ok(AgentDetail {
                row: d.reg.row(&rec).map_err(refused)?,
                requests: d.reg.open_requests(Some(&p.id)).map_err(refused)?,
            })
        }
        "agents.spawn" => {
            let spec: SpawnSpec = params(p)?;
            ok(d.spawn(spec, caller_id.as_ref()).await.map_err(refused)?)
        }
        "agents.send" => {
            let p: SendParams = params(p)?;
            let (text, mode) = (p.text, p.mode);
            let origin = caller_origin(d, caller_id.as_ref())?;
            ok(ask(d, &p.id, |reply| Cmd::Send {
                text,
                mode,
                origin,
                reply,
            })
            .await?)
        }
        "agents.interrupt" => {
            let p: IdParams = params(p)?;
            let cleared = ask(d, &p.id, |reply| Cmd::Interrupt { reply }).await?;
            ok(InterruptResult { cleared })
        }
        "agents.stop" => {
            let p: StopParams = params(p)?;
            let mode = p.mode;
            ask(d, &p.id, |reply| Cmd::Stop { mode, reply }).await?;
            ok(json!({}))
        }
        "agents.remove" => {
            let p: RemoveParams = params(p)?;
            ok(ask(d, &p.id, |reply| Cmd::Remove {
                workspace: p.workspace,
                reply,
            })
            .await?)
        }
        "agents.resume" => {
            let p: IdParams = params(p)?;
            ask(d, &p.id, |reply| Cmd::Resume { reply }).await?;
            ok(json!({}))
        }
        "workspaces.diff" => {
            let p: WorkspaceParams = params(p)?;
            let agent = d
                .reg
                .agent(&p.id)
                .map_err(refused)?
                .ok_or_else(|| refused(format!("unknown agent {}", p.id)))?;
            let workspace_id = agent
                .workspace_id
                .ok_or_else(|| refused(format!("agent {} has no workspace", p.id)))?;
            let workspace = d
                .reg
                .workspace(&workspace_id)
                .map_err(refused)?
                .ok_or_else(|| refused(format!("unknown workspace {workspace_id}")))?;
            if workspace.state != "active" {
                return Err(refused(format!("workspace is {}", workspace.state)));
            }
            let base = workspace
                .base_commit
                .ok_or_else(|| refused("workspace has no pinned base"))?;
            let (jj, path) = (d.cfg.jj.clone(), workspace.path.clone());
            let result = tokio::task::spawn_blocking(move || jj.diff_with_stat(&path, &base))
                .await
                .map_err(|e| refused(format!("jj diff task: {e}")))?
                .map_err(|e| refused(e.to_string()))?;
            d.reg
                .set_workspace_diffstat(&workspace_id, &result.1)
                .map_err(refused)?;
            d.publish_row(&agent.id);
            ok(result.0)
        }
        "workspaces.forget" => {
            let p: ForgetWorkspaceParams = params(p)?;
            let agent = d
                .reg
                .agent(&p.id)
                .map_err(refused)?
                .ok_or_else(|| refused(format!("unknown agent {}", p.id)))?;
            let workspace_id = agent
                .workspace_id
                .ok_or_else(|| refused(format!("agent {} has no workspace", p.id)))?;
            let workspace = d
                .reg
                .workspace(&workspace_id)
                .map_err(refused)?
                .ok_or_else(|| refused(format!("unknown workspace {workspace_id}")))?;
            d.forget_workspace(&workspace, p.delete_dir, None)
                .await
                .map_err(refused)?;
            Ok(json!({
                "path": workspace.path,
                "directoryDeleted": p.delete_dir,
            }))
        }
        "attach.begin" => {
            let p: AttachBeginParams = params(p)?;
            ok(ask(d, &p.id, |reply| Cmd::AttachBegin {
                force: p.force,
                reply,
            })
            .await?)
        }
        "attach.end" => {
            let p: AttachEndParams = params(p)?;
            ok(ask(d, &p.id, |reply| Cmd::AttachEnd {
                lease_id: p.lease_id,
                reply,
            })
            .await?)
        }
        "attach.release" => {
            let p: IdParams = params(p)?;
            ok(ask(d, &p.id, |reply| Cmd::AttachRelease { reply }).await?)
        }
        "attach.status" => {
            let p: IdParams = params(p)?;
            d.reg
                .agent(&p.id)
                .map_err(refused)?
                .ok_or_else(|| refused(format!("unknown agent {}", p.id)))?;
            ok(d.reg.lease(&p.id).map_err(refused)?.map(|l| l.status))
        }
        "transcript.get" => {
            let p: TranscriptParams = params(p)?;
            let limit = p.limit.unwrap_or(crate::history::DEFAULT_LIMIT);
            if !(1..=1000).contains(&limit) {
                return Err(RpcError::new(
                    RpcError::INVALID_PARAMS,
                    "transcript limit must be between 1 and 1000",
                ));
            }
            let rec = d
                .reg
                .agent(&p.id)
                .map_err(refused)?
                .ok_or_else(|| refused(format!("unknown agent {}", p.id)))?;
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
        "requests.list" => {
            let id = p.get("agentId").and_then(Value::as_str).map(AgentId::from);
            ok(d.reg.open_requests(id.as_ref()).map_err(refused)?)
        }
        "requests.respond" => {
            let p: RespondParams = params(p)?;
            let (req, state) = d
                .reg
                .request(&p.request_id)
                .map_err(refused)?
                .ok_or_else(|| refused(format!("unknown request {}", p.request_id)))?;
            if state != "open" {
                return Err(refused(format!("request is {state}")));
            }
            let (native_id, response) = (req.native_id, p.response);
            ask(d, &req.agent_id, |reply| Cmd::Respond {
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
