//! The JSON-RPC server on `demid.sock`. Same user only: the
//! peer uid must match. `hello` must come first and match the protocol
//! version.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use demi_protocol::PROTOCOL_VERSION;
use demi_protocol::agent::{Lifecycle, Role, SpawnSpec};
use demi_protocol::attach::{AttachBeginParams, AttachEndParams};
use demi_protocol::attachment::{
    self, AttachmentBatch, AttachmentBeginParams, AttachmentSendParams, AttachmentWriteParams,
};
use demi_protocol::authority::{
    self, AuthorityParams, ConfirmedOutcome, HandbackParams, HandbackQuietParams,
    ProjectAuthorityParams, TakeParams,
};
use demi_protocol::cache::CachePruneParams;
use demi_protocol::chat::{
    self, ChatStateParams, SetChatBlockSeenParams, SetChatPresentationParams,
};
use demi_protocol::control::{
    AgentControlParams, CommandAction, CommandSource, CompactParams, ConfigureParams,
    ModelScopeQuery, ModelScopeReply,
};
use demi_protocol::daemon::{
    AgentDetail, ClientKind, DaemonInfo, DaemonStatus, DirectorCreateParams, EligibleParams, Empty,
    Hello, IdParams, InterruptParams, NoEffect, Notification, RequestsListParams, ResolveParams,
    RespondParams, ResumeParams, RpcError, RpcRequest, RpcResponse, SendParams, SendReadyParams,
    StopMode, StopParams, SubscribeParams, TuiAlertsSubscribeParams, TuiPresence,
};
use demi_protocol::daemon::{method as rpc_method, notification};
use demi_protocol::delivery::{BridgeAckParams, ResultParams, WaitParams};
use demi_protocol::forest::AgentForest;
use demi_protocol::history::{RemoveParams, RemoveWorkspace, TranscriptParams};
use demi_protocol::ids::{AgentId, Cursor};

use demi_protocol::mcp::McpCatalogParams;
use demi_protocol::meta::Origin;
use demi_protocol::panel::{
    BridgePanelReply, BridgePanelSettle, PanelCall, PanelOp, PanelRefusal, PanelReply,
};
use demi_protocol::project::{self, NewLeadRepliesParams};
use demi_protocol::workspace::{ForgetWorkspaceParams, ForgetWorkspaceResult};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{broadcast, mpsc, oneshot};

use crate::agent::{AdmissionRejection, AttachBeginError, AttachReleaseError, Cmd};
use crate::authority::{Action, Permit};
use crate::board_rpc;
use crate::daemon::Daemon;
use crate::registry::{
    AgentRecord, ChatWriteError, RequestState, Transfer, TxError, WorkspaceRecord,
};

#[path = "topics_rpc.rs"]
mod topics_rpc;

const ACCEPT_BACKOFF: std::time::Duration = std::time::Duration::from_millis(100);

type RpcResult = std::result::Result<Value, RpcError>;

mod authority_rpc;
#[cfg(test)]
mod authority_tests;
mod cleanup;
#[cfg(test)]
mod project_create_tests;
mod send_ready;
use authority_rpc::*;

fn refused(e: impl Into<String>) -> RpcError {
    RpcError::new(RpcError::REFUSED, e)
}

fn no_effect(evidence: NoEffect, message: impl Into<String>) -> RpcError {
    RpcError {
        no_effect: Some(evidence),
        ..refused(message)
    }
}

fn chat_write_error(error: ChatWriteError) -> RpcError {
    match error {
        ChatWriteError::Refused(reason) => no_effect(NoEffect::Refused, reason),
        ChatWriteError::Sql(_) => refused(error.to_string()),
    }
}

fn require_project_owner(owner: bool) -> std::result::Result<(), RpcError> {
    if owner {
        Ok(())
    } else {
        Err(no_effect(
            NoEffect::Refused,
            "lightweight project operations are owner-only",
        ))
    }
}

fn transaction_write_error(error: TxError) -> RpcError {
    match error {
        TxError::Refused(reason) => no_effect(NoEffect::Refused, reason),
        TxError::Sql(error) => refused(format!("registry: {error}")),
    }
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
    let batch = pending
        .remove(token)
        .ok_or_else(|| refused("unknown, stale or foreign bridge claim token"))?;
    batch.accept();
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
// Private demid UDS ingress, not the harness stdout or journal. Keep ordinary
// payloads much larger than the separate 64 KiB panel limit.
const MAX_RPC_LINE: usize = 16 * 1024 * 1024;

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
    panel: Option<crate::panel::WireFence>,
    claim: Option<crate::delivery::WaitClaim>,
    permits: Vec<Permit>,
}
impl From<String> for Out {
    fn from(text: String) -> Self {
        Self {
            text,
            claim: None,
            panel: None,
            permits: Vec::new(),
        }
    }
}

async fn connection(d: Arc<Daemon>, s: UnixStream) {
    let (r, mut w) = s.into_split();
    let (out, mut rx) = mpsc::channel::<Out>(OUTBOX);
    let writer = tokio::spawn(async move {
        while let Some(Out {
            mut text,
            claim,
            mut panel,
            permits: _permits,
        }) = rx.recv().await
        {
            text.push('\n');
            let mut bytes = text.as_bytes();
            if let Some(fence) = &mut panel {
                let first = loop {
                    if w.writable().await.is_err() {
                        return None;
                    }
                    match fence.first_write(|| w.try_write(bytes)) {
                        Some(Err(e)) if e.kind() == std::io::ErrorKind::WouldBlock => continue,
                        None => break None,
                        Some(Ok(0) | Err(_)) => return None,
                        Some(Ok(n)) => break Some(n),
                    }
                };
                let Some(n) = first else { continue };
                bytes = &bytes[n..];
            }
            if w.write_all(bytes).await.is_err() {
                return None;
            }
            if let Some(claim) = claim
                && let Err(e) = claim.commit()
            {
                eprintln!("demid: wait claim: {e}");
            }
        }
        Some(w)
    });
    let mut r = BufReader::new(r);
    let mut buf = Vec::new();
    let mut greeted = false;
    let mut caller_id: Option<AgentId> = None;
    // Client kind and identity are set only from a successful hello.
    let mut caller_kind: Option<ClientKind> = None;
    let mut tui_registration = None;
    let mut fresh_terminal_tui = false;
    let mut alert_feed = None;
    let mut tasks = Vec::new();
    let mut registration = None;
    let mut bridge_rx: Option<mpsc::UnboundedReceiver<crate::delivery::BridgeBatch>> = None;
    let mut model_rx: Option<mpsc::Receiver<crate::delivery::ScopeQuery>> = None;
    let owner_panel = crate::panel::Owner::default();
    let controller = owner_panel.life.clone();
    let owner_panel = Arc::new(tokio::sync::Mutex::new(owner_panel));
    let mut panel_registration: Option<crate::panel::Registration> = None;
    let mut panel_rx: Option<mpsc::Receiver<crate::panel::Query>> = None;
    let mut panel_queries = HashMap::<String, crate::panel::Pending>::new();
    let mut admitted_job: Option<String> = None;
    let mut model_queries = HashMap::<String, crate::delivery::ScopeQuery>::new();
    // Original typed reservations, scoped to this connection's claim tokens.
    let mut bridge_acks = HashMap::<String, crate::delivery::BridgeBatch>::new();
    loop {
        // read_until is cancellation-safe but preserves partial bytes in buf.
        tokio::select! {
            read = async {
                let left = MAX_RPC_LINE.saturating_sub(buf.len()) as u64;
                tokio::io::AsyncReadExt::take(&mut r,left).read_until(b'\n', &mut buf).await
            } => match read { Ok(0) | Err(_) => break, Ok(_) if buf.last()!=Some(&b'\n') => break, Ok(_) => {} },
            Some(q) = async { panel_rx.as_mut()?.recv().await } => {
                panel_queries.retain(|_,q| !q.is_closed());
                let apply = matches!(q.wire.op, PanelOp::Apply{..});
                let t = &panel_registration.as_ref().expect("panel channel has registration").target;
                // Release a provably unforwarded intent; never clear on write
                // timeout/disconnect after the notification entered the outbox.
                if !d.panels.current(t) || !d.rpc_live(&t.agent).unwrap_or(false) || (q.reply.is_closed() && !matches!(q.wire.op, PanelOp::Close{..})) || panel_queries.len() >= crate::panel::MAX_PENDING {
                    q.reply.send(crate::panel::refused(PanelRefusal::Unavailable));
                    continue
                }
                if apply { admitted_job=q.wire.job.clone(); }
                panel_queries.insert(q.wire.token.clone(),q.reply);
                let push=line(&Notification::BridgePanel(q.wire));
                if out.try_send(Out{text:push,claim:None,panel:q.fence,permits:Vec::new()}).is_err() {break}
                continue;
            }
            Some(query) = async { model_rx.as_mut()?.recv().await } => {
                model_queries.retain(|_, reply| !reply.is_closed());
                if !query.is_closed() && model_queries.len() < crate::delivery::MAX_SCOPE_QUERIES {
                    let token = crate::util::ulid();
                    let push = Notification::BridgeModelScope(ModelScopeQuery { token: token.clone() });
                    model_queries.insert(token, query);
                    if out.send(line(&push).into()).await.is_err() { break }
                }
                continue;
            }
            // Before a bridge hello or after the superseded receiver drains, only read RPCs.
            Some(mut batch) = async { bridge_rx.as_mut()?.recv().await } => {
                if !registration.as_ref().is_some_and(crate::delivery::BridgeRegistration::current) { break; }
                let token = loop {
                    let candidate = crate::util::ulid();
                    if !bridge_acks.contains_key(&candidate) {
                        break candidate;
                    }
                };
                let claim = match batch.admit(&d, token.clone()) {
                    Ok(Some(claim)) => claim,
                    Ok(None) => continue,
                    Err(e) => {
                        eprintln!("demid: bridge offer admission: {e}");
                        continue;
                    }
                };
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
                fresh_terminal_tui = false;
                let err = Err(RpcError::new(RpcError::PARSE, e.to_string()));
                let _ = out.send(response(Value::Null, err).into()).await;
                continue;
            }
        };
        let id = req.id.clone();
        // A dedicated alert socket must have done nothing but hello so far.
        let alert_eligible = std::mem::take(&mut fresh_terminal_tui);
        // These mutations require a request so the caller can receive its
        // own result, not an unacknowledged JSON-RPC notification.
        if id.is_none()
            && (attachment_rpc(&req.method)
                || matches!(
                    req.method.as_str(),
                    rpc_method::PROJECT_CREATE
                        | rpc_method::PROJECT_RECOVER_HELD
                        | rpc_method::PROJECT_TAKE_QUIET
                        | rpc_method::PROJECT_HANDBACK_QUIET
                        | rpc_method::PROJECT_HANDBACK_LIVE
                        | rpc_method::PROJECT_TAKE_ARCHIVE
                        | rpc_method::ARTIFACTS_UNPUBLISH
                ))
        {
            continue;
        }
        // A mismatched owner client may still stop an old daemon. That
        // does not imply the registry is compatible with another version.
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
                            let kind = ordinary_client_kind(h.client);
                            caller_kind = Some(kind);
                            caller_id = h.agent_id;
                            fresh_terminal_tui =
                                h.client == ClientKind::TerminalTui && caller_id.is_none();
                            match kind {
                                ClientKind::Tui if caller_id.is_none() => {
                                    tui_registration = Some(d.notifications.register_tui());
                                }
                                ClientKind::Bridge => {
                                    if let Some(agent) = &caller_id {
                                        let (guard, rx, scope_rx) =
                                            crate::delivery::register_bridge(
                                                d.clone(),
                                                agent.clone(),
                                                h.bridge_coordination,
                                            );
                                        if let Some((guard, rx)) =
                                            crate::panel::Hub::register(&d, agent, h.panel_launch)
                                        {
                                            panel_registration = Some(guard);
                                            panel_rx = Some(rx);
                                        }
                                        registration = Some(guard);
                                        bridge_rx = Some(rx);
                                        model_rx = Some(scope_rx);
                                    }
                                }
                                ClientKind::Cli
                                | ClientKind::Tui
                                | ClientKind::TerminalTui
                                | ClientKind::Mcp => {}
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
                    params::<TuiPresence>(req.params).and_then(|presence| {
                        match presence {
                            // Acknowledge older clients without tracking their selection.
                            TuiPresence::Desktop(_) => {}
                            TuiPresence::Input { settled_input } => {
                                if !registration.report_input(settled_input.last_input_monotonic_ms)
                                {
                                    return Err(refused(
                                        "input presence requires a live TUI event feed",
                                    ));
                                }
                            }
                        }
                        Ok(json!({}))
                    })
                } else {
                    Err(refused("only an owner TUI client may report presence"))
                };
                reply(&out, id, result).await;
            }
            rpc_method::TUI_ALERTS_SUBSCRIBE => {
                if !alert_eligible || id.is_none() {
                    reply(
                        &out,
                        id,
                        Err(refused(
                            "alerts require a dedicated modern owner TUI connection",
                        )),
                    )
                    .await;
                    continue;
                }
                if let Err(error) = params::<TuiAlertsSubscribeParams>(req.params) {
                    reply(&out, id, Err(error)).await;
                    continue;
                }
                alert_feed = Some(d.notifications.register_alerts());
                reply(&out, id, Ok(json!({}))).await;
                break;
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
                    let tui_feed = tui_registration
                        .as_ref()
                        .map(|registration| registration.start_feed());
                    tasks.push(tokio::spawn(forward(
                        d.clone(),
                        p,
                        rx,
                        out.clone(),
                        tui_feed,
                    )));
                }
            }
            rpc_method::PANEL_CALL => {
                if caller_kind != Some(ClientKind::Tui) || caller_id.is_some() {
                    reply(
                        &out,
                        id,
                        Err(refused("panels require an owner TUI connection")),
                    )
                    .await;
                    continue;
                }
                let Ok(call) = serde_json::from_value::<PanelCall>(req.params) else {
                    reply(&out, id, Err(refused("invalid panel request"))).await;
                    continue;
                };
                if let PanelOp::Close { instance } = &call.op {
                    let result = if controller.close(&call.agent_id, instance) {
                        if let Ok(mut owner) = owner_panel.try_lock() {
                            owner.reap_closed();
                        }
                        PanelReply::Closed
                    } else {
                        crate::panel::refused(PanelRefusal::Stale)
                    };
                    reply(&out, id, ok(result)).await;
                    continue;
                }
                let Ok(mut owner) = owner_panel.clone().try_lock_owned() else {
                    reply(&out, id, ok(crate::panel::refused(PanelRefusal::Busy))).await;
                    continue;
                };
                let (out, d) = (out.clone(), d.clone());
                tasks.push(tokio::spawn(async move {
                    let result = owner.call(&d, call).await;
                    owner.reap_closed();
                    reply(&out, id, ok(result)).await;
                }));
            }
            rpc_method::BRIDGE_REPORT_CHECK => {
                // Same headless-session registration as native panels: never
                // accept an agent ID or a role selected by the request body.
                let result = (|| {
                    let p: project::ReportCheckParams = params(req.params)?;
                    let Some(t) = panel_registration.as_ref().map(|r| &r.target) else {
                        return Err(refused("not a headless bridge"));
                    };
                    if p.launch != t.launch || !d.panels.current(t) {
                        return Err(refused("stale report check"));
                    }
                    ok(d.report_check(&t.agent, t.launch).map_err(refused)?)
                })();
                reply(&out, id, result).await;
            }
            rpc_method::BRIDGE_PANEL_REPLY => {
                let result = (|| {
                    let t = &panel_registration
                        .as_ref()
                        .ok_or_else(|| refused("not a panel bridge"))?
                        .target;
                    if !d.panels.current(t)
                        || serde_json::to_vec(&req.params)
                            .map_or(true, |p| p.len() > demi_protocol::panel::MAX_BYTES + 256)
                    {
                        return Err(refused("invalid panel reply"));
                    }
                    let p: BridgePanelReply = serde_json::from_value(req.params)
                        .map_err(|_| refused("invalid panel reply"))?;
                    if !p.reply.valid() {
                        return Err(refused("invalid panel reply"));
                    }
                    let tx = panel_queries
                        .remove(&p.token)
                        .ok_or_else(|| refused("no matching panel request"))?;
                    tx.send(p.reply);
                    ok(Empty::default())
                })();
                reply(&out, id, result).await;
            }
            rpc_method::BRIDGE_PANEL_SETTLE => {
                let result = (|| {
                    let t = &panel_registration
                        .as_ref()
                        .ok_or_else(|| refused("not a panel bridge"))?
                        .target;
                    let p: BridgePanelSettle = serde_json::from_value(req.params)
                        .map_err(|_| refused("invalid panel settlement"))?;
                    if admitted_job.as_deref() != Some(&p.job)
                        || !p.phase.terminal()
                        || p.phase == demi_protocol::panel::PanelPhase::Unknown
                    {
                        return Err(refused("no matching settled panel job"));
                    }
                    crate::panel::settle(&d, t, &p.job)
                        .map_err(|_| refused("no matching panel intent"))?;
                    admitted_job = None;
                    ok(Empty::default())
                })();
                reply(&out, id, result).await;
            }
            rpc_method::BRIDGE_ACK => {
                let result = params::<BridgeAckParams>(req.params).and_then(|p| {
                    ack_bridge(
                        registration
                            .as_ref()
                            .is_some_and(crate::delivery::BridgeRegistration::current),
                        &mut bridge_acks,
                        &p.token,
                    )
                });
                reply(&out, id, result).await;
            }
            rpc_method::BRIDGE_MODEL_SCOPE_REPLY => {
                let result = params::<ModelScopeReply>(req.params).and_then(|p| {
                    let Some(query) = model_queries.remove(&p.token) else {
                        return Err(refused(
                            "no pending model scope query on this bridge connection",
                        ));
                    };
                    query
                        .send(p.scope)
                        .map_err(|_| refused("model scope query expired"))?;
                    ok(Empty::default())
                });
                reply(&out, id, result).await;
            }
            rpc_method::AGENTS_WAIT => {
                if let Some(id) = id {
                    let epochs = match crate::delivery::wait_epochs(&d, caller_id.as_ref()) {
                        Ok(epochs) => epochs,
                        Err(e) => {
                            reply(&out, Some(id), Err(refused(e))).await;
                            continue;
                        }
                    };
                    let (d, out, caller) = (d.clone(), out.clone(), caller_id.clone());
                    tasks.push(tokio::spawn(async move {
                        let result = match params::<WaitParams>(req.params) {
                            Ok(p) => match authorize_wait(&d, caller.as_ref(), &p) {
                                Ok(()) => {
                                    crate::delivery::wait_admitted(d, caller.clone(), p, epochs)
                                        .await
                                        .map_err(refused)
                                }
                                Err(e) => Err(e),
                            },
                            Err(e) => Err(e),
                        };
                        let message = match result {
                            Ok(claim) => Out {
                                panel: None,
                                text: response(id, ok(claim.result(caller.as_ref()))),
                                claim: Some(claim),
                                permits: Vec::new(),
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
                // Bound queued owner import work as well as active disk jobs.
                let slot = if attachment_rpc(&req.method) {
                    match d.attachments.rpc_slots.clone().try_acquire_owned() {
                        Ok(slot) => Some(slot),
                        Err(_) => {
                            reply(
                                &out,
                                id,
                                Err(no_effect(
                                    NoEffect::NotAttempted,
                                    "Attachment service is busy",
                                )),
                            )
                            .await;
                            continue;
                        }
                    }
                } else {
                    None
                };
                let (d, out, caller_id, caller_kind) =
                    (d.clone(), out.clone(), caller_id.clone(), caller_kind);
                let permits = match admit_rpc(
                    &d,
                    &req.method,
                    &req.params,
                    caller_id.as_ref(),
                    caller_kind,
                ) {
                    Ok(permits) => permits,
                    Err(e) => {
                        reply(&out, id, Err(e)).await;
                        continue;
                    }
                };
                let mutating = authority_mutation(&req.method);
                let task = tokio::spawn(async move {
                    let _slot = slot;
                    let r = call(&d, &req.method, req.params, caller_id, caller_kind).await;
                    if let Some(id) = id {
                        let _ = out
                            .send(Out {
                                text: response(id, r),
                                permits,
                                claim: None,
                                panel: None,
                            })
                            .await;
                    }
                });
                // An admitted mutation can already be in an actor queue.
                // Cancelling only the socket future would drop its fence too early.
                if !mutating {
                    tasks.push(task);
                }
            }
        }
        tasks.retain(|t| !t.is_finished());
    }
    controller.disconnect(); // synchronously revoke every not-yet-written Apply
    drop(tui_registration);
    for t in tasks {
        t.abort();
    }
    drop(registration);
    drop(bridge_rx);
    drop(bridge_acks);
    if let Some((_alert_registration, mut alerts)) = alert_feed {
        // Drain the hello and subscribe receipts before taking exclusive
        // ownership of the dedicated socket's writer.
        drop(out);
        if let Ok(Some(mut w)) = writer.await {
            while let Some(alert) = tokio::select! {
                biased;
                _ = r.fill_buf() => None, // closed, or unexpected further RPC
                alert = alerts.recv() => alert,
            } {
                if !crate::notifications::monotonic_ms().is_some_and(|now| alert.is_fresh(now)) {
                    continue;
                }
                let message = line(&Notification::TuiAlert(alert)) + "\n";
                // A stalled terminal feed cannot block any other RPC or feed.
                if !matches!(
                    tokio::time::timeout(
                        std::time::Duration::from_secs(1),
                        w.write_all(message.as_bytes())
                    )
                    .await,
                    Ok(Ok(()))
                ) {
                    break;
                }
            }
        }
    } else {
        // Cancellation drops queued claims; disconnected waits never consume them.
        writer.abort();
        let _ = writer.await;
    }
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
    tui_feed: Option<Arc<()>>,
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
        // A same-ID director can now own a different session. An old
        // cursor must rehydrate the current conversation, not replay the
        // end of the archived one (even if the ring still reaches it).
        if !d
            .reg
            .conversation(id)
            .is_ok_and(|c| c.generation == 0 || since.launch >= c.first_launch)
        {
            if !send(&Notification::Resync(IdParams { id: id.clone() })) {
                return;
            }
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
                drop(tui_feed);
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
            // Bridge traffic and terminal alerts have dedicated paths,
            // never the ordinary event feed.
            Notification::Lagged
            | Notification::BridgeClaim(_)
            | Notification::BridgeModelScope(_)
            | Notification::BridgePanel(_)
            | Notification::TuiAlert(_) => false,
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

impl Refusal for TxError {
    fn into_rpc(self) -> RpcError {
        transaction_write_error(self)
    }
}

impl Refusal for crate::recovery::ResumeError {
    fn into_rpc(self) -> RpcError {
        match self {
            Self::Refused(reason) => no_effect(NoEffect::Refused, reason),
            Self::Unconfirmed(reason) => refused(reason),
        }
    }
}

impl Refusal for crate::agent::FreshError {
    fn into_rpc(self) -> RpcError {
        match self {
            Self::Refused(reason) => no_effect(NoEffect::Refused, reason),
            Self::Unconfirmed(reason) => refused(reason),
        }
    }
}

impl Refusal for crate::agent::AttachmentSendError {
    fn into_rpc(self) -> RpcError {
        match self {
            Self::Refused(reason) => no_effect(NoEffect::Refused, reason),
            Self::Unconfirmed(reason) => refused(reason),
        }
    }
}

impl Refusal for AttachBeginError {
    fn into_rpc(self) -> RpcError {
        match self {
            Self::NotAdmitted(reason) => RpcError {
                no_effect: Some(NoEffect::Refused),
                ..RpcError::new(RpcError::ATTACH_NOT_ADMITTED, reason)
            },
            Self::Unconfirmed(reason) => refused(reason),
        }
    }
}

impl Refusal for AttachReleaseError {
    fn into_rpc(self) -> RpcError {
        let (code, evidence) = match &self {
            Self::NoActiveLease => (RpcError::ATTACH_NO_ACTIVE_LEASE, Some(NoEffect::Refused)),
            Self::TooLate => (RpcError::ATTACH_TOO_LATE, Some(NoEffect::Refused)),
            Self::SessionLocked { .. } => {
                (RpcError::ATTACH_SESSION_LOCKED, Some(NoEffect::Refused))
            }
            Self::ZmxSessionLive { .. } => {
                (RpcError::ATTACH_ZMX_SESSION_LIVE, Some(NoEffect::Refused))
            }
            Self::LeaseLost | Self::ProofUnavailable(_) => (RpcError::REFUSED, None),
        };
        RpcError {
            no_effect: evidence,
            ..RpcError::new(code, self.to_string())
        }
    }
}

/// Only the viewer's checked feedback transaction supplies a target here.
/// Never infer a sender or a request to revise from prompt text.
pub(crate) async fn artifact_feedback(
    d: &Arc<Daemon>,
    id: &AgentId,
    text: String,
    revision: Option<demi_protocol::artifact::ArtifactPublication>,
) -> &'static str {
    let Ok(authority) = d.reg.authority(id) else {
        return "held";
    };
    let fence = authority.map(|a| authority::AuthorityFence {
        lead_id: a.lead_id,
        revision: a.revision,
    });
    let action = Action::ArtifactFeedback {
        fence: fence.as_ref(),
    };
    let Ok(_permit) = d.reg.coordination.admit(&d.reg, None, id, action) else {
        return "held";
    };
    match ask(d, id, |reply| Cmd::ArtifactFeedback {
        text,
        revision,
        reply,
    })
    .await
    {
        Ok(_) => "accepted",
        Err(err) if err.no_effect.is_some() => "held",
        // A lost receipt isn't proof that a prompt was never consumed.
        Err(_) => "received",
    }
}

/// Sends a command to an agent's actor and waits for its answer.
async fn ask<T, E: Refusal>(
    d: &Arc<Daemon>,
    id: &AgentId,
    make: impl FnOnce(oneshot::Sender<std::result::Result<T, E>>) -> Cmd,
) -> std::result::Result<T, RpcError> {
    ask_eligible(d, id, false, make).await
}

async fn ask_eligible<T, E: Refusal>(
    d: &Arc<Daemon>,
    id: &AgentId,
    require_eligible: bool,
    make: impl FnOnce(oneshot::Sender<Result<T, E>>) -> Cmd,
) -> Result<T, RpcError> {
    let h = d
        .handle(id)
        .map_err(|e| no_effect(NoEffect::NotAttempted, e))?;
    let (reply, receipt) = oneshot::channel();
    let (rejected, rejection) = oneshot::channel();
    h.tx.send(Cmd::Rpc {
        command: Box::new(make(reply)),
        require_eligible,
        rejected,
    })
    .map_err(|_| no_effect(NoEffect::NotAttempted, "agent task ended"))?;

    // Only a positive gate result can distinguish a rejection from a
    // command whose existing receipt was lost after it entered the mailbox.
    let (receipt, rejection) = tokio::join!(receipt, rejection);
    match rejection {
        Ok(AdmissionRejection::Skipped(reason)) => {
            Err(RpcError::new(RpcError::NOT_ELIGIBLE, reason))
        }
        Ok(AdmissionRejection::Refused(reason)) => Err(no_effect(NoEffect::Refused, reason)),
        Ok(AdmissionRejection::SendBlockedByCompaction) => Err(RpcError {
            no_effect: Some(NoEffect::Refused),
            ..RpcError::new(
                RpcError::SEND_BLOCKED_BY_COMPACTION,
                "Message was not sent or queued: recipient is compacting or draining queued owner input",
            )
        }),
        Err(_) => receipt
            .map_err(|_| refused("agent task ended"))?
            .map_err(Refusal::into_rpc),
    }
}

/// An old unbound TUI cannot review a rotated conversation. Other callers
/// can still omit the expectation to address the current agent.
fn tui_conversation_generation(
    generation: Option<u32>,
    kind: Option<ClientKind>,
    caller: Option<&AgentId>,
) -> Option<u32> {
    generation.or((caller.is_none() && kind == Some(ClientKind::Tui)).then_some(0))
}

fn require_tree_owner(
    guarded: bool,
    kind: Option<ClientKind>,
    caller: Option<&AgentId>,
) -> Result<(), RpcError> {
    if guarded && !is_owner_client(kind, caller) {
        return Err(no_effect(
            NoEffect::Refused,
            "Tree operations are owner-only",
        ));
    }
    Ok(())
}

fn ordinary_client_kind(kind: ClientKind) -> ClientKind {
    match kind {
        ClientKind::TerminalTui => ClientKind::Tui,
        _ => kind,
    }
}

fn hello(d: &Arc<Daemon>, p: Value) -> std::result::Result<(Value, Hello), RpcError> {
    let h: Hello = params(p)?;
    if h.protocol_version != PROTOCOL_VERSION {
        return Err(RpcError::new(
            RpcError::VERSION,
            format!(
                "protocol {} != daemon {PROTOCOL_VERSION}; use a matching client or bridge. \
                 See docs/guide.md before switching versions.",
                h.protocol_version
            ),
        ));
    }
    if let Some(id) = &h.agent_id {
        caller_agent(d, id)?;
    } else if matches!(h.client, ClientKind::Bridge | ClientKind::Mcp) {
        return Err(refused("an agent client must bind an agent id at hello"));
    }
    let mut capabilities = vec![
        "attach.pi.zmx".into(),
        demi_protocol::panel::CAPABILITY.into(),
        "boards.v1".into(),
        "director.threads.v1".into(),
        "director.repo-choices.v1".into(),
        "boards.repo.v1".into(),
        project::CAPABILITY.into(),
        project::HISTORY_CAPABILITY.into(),
        "artifacts.v1".into(),
    ];
    let kind = ordinary_client_kind(h.client);
    if is_owner_client(Some(kind), h.agent_id.as_ref()) {
        if h.client == ClientKind::TerminalTui {
            capabilities.push(demi_protocol::daemon::TUI_ALERTS_CAPABILITY.into());
        }
        if kind == ClientKind::Tui {
            capabilities.push(demi_protocol::conversation::FRESH_CAPABILITY.into());
            capabilities.push(demi_protocol::artifact::ARTIFACT_UNPUBLISH_CAPABILITY.into());
            capabilities.push(attachment::CAPABILITY.into());
            if d.cfg.harness.supports_lightweight() {
                capabilities.push(attachment::PROJECT_CAPABILITY.into());
            }
            capabilities.push(format!(
                "{}{}",
                attachment::GENERATION_PREFIX,
                d.attachments.generation
            ));
        }
        capabilities.push(demi_protocol::daemon::WRITER_REVIEW_CAPABILITY.into());
        capabilities.push(chat::CAPABILITY.into());
        capabilities.push(authority::AUTHORITY_CAPABILITY.into());
        capabilities.push(authority::QUIET_TAKE_CAPABILITY.into());
        capabilities.push(authority::QUIET_HANDBACK_CAPABILITY.into());
        capabilities.push(authority::LIVE_HANDOFF_CAPABILITY.into());
        if d.cfg.harness.supports_lightweight() {
            capabilities.push(project::LIGHTWEIGHT_PROJECTS_CAPABILITY.into());
            capabilities.push(project::PROJECT_REPOSITORY_CAPABILITY.into());
            if d.cfg.harness.validate_project_mcp().is_ok() {
                capabilities.push(project::PROJECT_MCP_CAPABILITY.into());
            }
            if d.cfg.harness.validate_project_launch_options().is_ok() {
                capabilities.push(project::PROJECT_LAUNCH_OPTIONS_CAPABILITY.into());
            }
        }
        capabilities.push(demi_protocol::topics::TOPICS_CAPABILITY.into());
        capabilities.push(project::REPORTS_CAPABILITY.into());
        capabilities.push(demi_protocol::topics::DIRECTOR_TOPICS_CAPABILITY.into());
        capabilities.push(demi_protocol::daemon::TREE_ELIGIBILITY_CAPABILITY.into());
        capabilities.push(demi_protocol::daemon::TREE_PARK_CAPABILITY.into());
    }
    if kind == ClientKind::Tui
        && h.agent_id.is_none()
        && d.cfg
            .ntfy
            .as_ref()
            .is_some_and(|config| config.uses_settled_input())
    {
        capabilities.push(demi_protocol::daemon::TUI_SETTLED_INPUT_CAPABILITY.into());
    }
    let result = DaemonInfo {
        daemon_version: env!("CARGO_PKG_VERSION").into(),
        protocol_version: PROTOCOL_VERSION,
        capabilities,
        notification_settings: d.cfg.notify,
    };
    Ok((
        serde_json::to_value(result).expect("hello result serializes"),
        h,
    ))
}

fn is_in_subtree(
    d: &Daemon,
    root: &AgentId,
    target: &AgentId,
    include_root: bool,
) -> std::result::Result<bool, RpcError> {
    d.reg
        .in_subtree(root, target, include_root)
        .map_err(refused)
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
    if !d
        .reg
        .coordination
        .can_read(&d.reg, caller_id, target)
        .map_err(refused)?
    {
        return Err(no_effect(
            NoEffect::Refused,
            "the owner is handling this project directly",
        ));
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
    let ids: HashSet<_> = AgentForest::new(agents.iter().map(|a| (&a.id, a.parent_id.as_ref())))
        .reachable_ids(&root)
        .into_iter()
        .cloned()
        .collect();
    let mut visible = Vec::new();
    for a in agents.into_iter().filter(|a| ids.contains(&a.id)) {
        if d.reg
            .coordination
            .can_read(&d.reg, Some(caller), &a.id)
            .map_err(refused)?
        {
            visible.push(a);
        }
    }
    Ok(visible)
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
        return Err(no_effect(
            NoEffect::Refused,
            format!(
                "an agent cannot {verb} itself; {target} is your own id (your parent is in your `agents` row)"
            ),
        ));
    }
    let caller = caller_agent(d, caller_id)?;
    if parent_ok && caller.parent_id.as_ref() == Some(target) {
        return Ok(());
    }
    if is_in_subtree(d, caller_id, target, false)? {
        return Ok(());
    }
    Err(no_effect(
        NoEffect::Refused,
        format!(
            "{target} is outside your reach: an agent may {verb} only {}its own descendants",
            if parent_ok { "its parent and " } else { "" }
        ),
    ))
}

/// Explicit waits must cover descendants only, just like implicit waits.
fn authorize_wait(
    d: &Daemon,
    caller_id: Option<&AgentId>,
    p: &WaitParams,
) -> std::result::Result<(), RpcError> {
    let mut visible = 0;
    for id in p.ids.iter().flatten() {
        agent(d, id)?;
        authorize_target(d, caller_id, id, "wait on", false)?;
        if d.reg
            .coordination
            .can_read(&d.reg, caller_id, id)
            .map_err(refused)?
        {
            visible += 1;
        }
    }
    if visible == 0 && p.ids.as_ref().is_some_and(|ids| !ids.is_empty()) {
        return Err(no_effect(
            NoEffect::Refused,
            "the owner is handling the selected projects directly",
        ));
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
    d.panels.check_prompt(target, &text).map_err(refused)?;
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

fn attachment_rpc(method: &str) -> bool {
    matches!(
        method,
        rpc_method::ATTACHMENTS_BEGIN
            | rpc_method::ATTACHMENTS_BEGIN_PROJECT
            | rpc_method::ATTACHMENTS_RETAIN_PROJECTS
            | rpc_method::ATTACHMENTS_WRITE
            | rpc_method::ATTACHMENTS_COMMIT
            | rpc_method::ATTACHMENTS_CANCEL
            | rpc_method::ATTACHMENTS_SEND
    )
}

fn require_attachment_owner(
    kind: Option<ClientKind>,
    caller: Option<&AgentId>,
) -> std::result::Result<(), RpcError> {
    if kind != Some(ClientKind::Tui) || caller.is_some() {
        return Err(no_effect(
            NoEffect::Refused,
            "Attachment imports and sends are owner-TUI only",
        ));
    }
    Ok(())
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

fn require_artifact_owner_tui(
    kind: Option<ClientKind>,
    caller: Option<&AgentId>,
) -> std::result::Result<(), RpcError> {
    if kind == Some(ClientKind::Tui) && is_owner_client(kind, caller) {
        Ok(())
    } else {
        Err(no_effect(
            NoEffect::Refused,
            "artifact unpublish is owner TUI only",
        ))
    }
}

fn artifact_scope(
    d: &Daemon,
    kind: Option<ClientKind>,
    caller: Option<&AgentId>,
    selected: Option<AgentId>,
) -> std::result::Result<Option<AgentId>, RpcError> {
    if is_owner_client(kind, caller) {
        return Ok(selected);
    }
    if let Some(caller) = caller
        && matches!(kind, Some(ClientKind::Bridge | ClientKind::Cli))
        && selected.as_ref().is_none_or(|id| id == caller)
    {
        caller_agent(d, caller)?;
        return Ok(Some(caller.clone()));
    }
    Err(refused(
        "artifacts are scoped to their creator or the owner",
    ))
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
    if matches!(
        method,
        rpc_method::CHAT_STATE
            | rpc_method::CHAT_STATE_V2
            | rpc_method::CHAT_SET_PRESENTATION
            | rpc_method::CHAT_SET_BLOCK_SEEN
    ) && !is_owner_client(caller_kind, caller_id.as_ref())
    {
        return Err(no_effect(NoEffect::Refused, "Quiet Chat is owner-only"));
    }
    if matches!(
        method,
        rpc_method::PROJECT_NEW_LEAD_REPLIES
            | rpc_method::PROJECT_SEE_LEAD_REPLIES
            | rpc_method::PROJECT_LEAD_REPLY_HISTORY
    ) && !is_owner_client(caller_kind, caller_id.as_ref())
    {
        return Err(no_effect(
            NoEffect::Refused,
            "lead reply attention is owner-only",
        ));
    }
    let owner = is_owner_client(caller_kind, caller_id.as_ref());
    // Protocol-9 TUIs without a draft fence only know generation zero.
    // Let the actor compare in mailbox order, including during Fresh shutdown.
    let implicit_send_generation =
        (caller_id.is_none() && caller_kind == Some(ClientKind::Tui)).then_some(0);
    let topic = |p| topics_rpc::dispatch(d, method, p, owner, implicit_send_generation);
    match method {
        rpc_method::PROJECT_MCP_CATALOG => {
            require_project_owner(owner)?;
            ok(d.project_mcp_catalog(params(p)?).await.map_err(refused)?)
        }
        rpc_method::PROJECT_LAUNCH_OPTIONS => {
            require_project_owner(owner)?;
            let p: project::ProjectLaunchOptionsParams = params(p)?;
            ok(d.project_launch_options(&p.director_id).map_err(refused)?)
        }
        rpc_method::PROJECT_CREATE => {
            require_project_owner(owner)?;
            let p: demi_protocol::project::ProjectCreateParams = params(p)?;
            if p.files.is_some() {
                require_attachment_owner(caller_kind, caller_id.as_ref())?;
            }
            validate_operation_id(&p.operation_id)?;
            ok(d.create_lightweight_project(p)
                .await
                .map_err(transaction_write_error)?)
        }
        rpc_method::PROJECT_CREATE_STATUS => {
            require_project_owner(owner)?;
            let p: demi_protocol::project::ProjectCreateStatusParams = params(p)?;
            validate_operation_id(&p.operation_id)?;
            ok(d.reg.project_create_status(p).map_err(refused)?)
        }
        rpc_method::PROJECT_RENAME => {
            require_project_owner(owner)?;
            let renamed = d
                .reg
                .rename_lightweight_project(params(p)?)
                .map_err(transaction_write_error)?;
            d.publish_replayed_row(&renamed.lead_id);
            ok(renamed)
        }
        rpc_method::PROJECT_AUTHORITY => {
            require_authority_owner(caller_kind, caller_id.as_ref())?;
            let p: ProjectAuthorityParams = params(p)?;
            if let Some(operation) = &p.operation_id {
                validate_operation_id(operation)?;
            }
            ok(d.reg
                .authority_status(&p.lead_id, p.operation_id.as_deref())
                .map_err(refused)?)
        }
        rpc_method::PROJECT_TAKE => {
            require_authority_owner(caller_kind, caller_id.as_ref())?;
            let p: TakeParams = params(p)?;
            validate_operation_id(&p.operation_id)?;
            ok(d.reg
                .coordination
                .transfer(d, Transfer::Take(&p))
                .await
                .map_err(transaction_write_error)?)
        }
        rpc_method::PROJECT_TAKE_QUIET => {
            require_authority_owner(caller_kind, caller_id.as_ref())?;
            let p: TakeParams = params(p)?;
            validate_operation_id(&p.operation_id)?;
            ok(d.reg
                .coordination
                .transfer(d, Transfer::TakeQuiet(&p))
                .await
                .map_err(transaction_write_error)?)
        }
        rpc_method::PROJECT_TAKE_ARCHIVE => {
            require_authority_owner(caller_kind, caller_id.as_ref())?;
            let p: authority::TakeArchiveParams = params(p)?;
            validate_operation_id(&p.take.operation_id)?;
            ok(d.reg
                .coordination
                .transfer(d, Transfer::TakeArchive(&p))
                .await
                .map_err(transaction_write_error)?)
        }
        rpc_method::PROJECT_HANDBACK_LIVE => {
            require_authority_owner(caller_kind, caller_id.as_ref())?;
            let p: HandbackQuietParams = params(p)?;
            validate_operation_id(&p.operation_id)?;
            ok(d.reg
                .coordination
                .transfer(d, Transfer::HandbackLive(&p))
                .await
                .map_err(transaction_write_error)?)
        }
        rpc_method::PROJECT_HANDBACK => {
            require_authority_owner(caller_kind, caller_id.as_ref())?;
            let p: HandbackParams = params(p)?;
            validate_operation_id(&p.operation_id)?;
            ok(d.reg
                .historical_handback(&p)
                .map_err(transaction_write_error)?)
        }
        rpc_method::PROJECT_HANDBACK_QUIET => {
            require_authority_owner(caller_kind, caller_id.as_ref())?;
            let p: HandbackQuietParams = params(p)?;
            validate_operation_id(&p.operation_id)?;
            ok(d.reg
                .coordination
                .transfer(d, Transfer::HandbackQuiet(&p))
                .await
                .map_err(transaction_write_error)?)
        }
        rpc_method::DIRECTOR_TOPICS => topic(p).await,
        rpc_method::DIRECTOR_TOPIC_HISTORY => topic(p).await,
        rpc_method::DIRECTOR_TOPIC_SEND => topic(p).await,
        rpc_method::DIRECTOR_TOPIC_RENAME => topic(p).await,
        rpc_method::DIRECTOR_TOPIC_LINK => topic(p).await,
        rpc_method::PROJECT_TOPICS => topic(p).await,
        rpc_method::PROJECT_TOPIC_CREATE => topic(p).await,
        rpc_method::PROJECT_TOPIC_HISTORY => topic(p).await,
        rpc_method::PROJECT_TOPIC_SEND => topic(p).await,
        rpc_method::PROJECT_UPDATE_CHECKPOINTS => topic(p).await,
        rpc_method::PROJECT_REPORT => topic(p).await,
        rpc_method::PROJECT_REPLY_HANDOFF => {
            require_authority_owner(caller_kind, caller_id.as_ref())?;
            let params: project::HandoffReplyParams = params(p)?;
            let id = params.target.authority.lead_id.clone();
            ok(ask(d, &id, |reply| Cmd::ReplyHandoff { params, reply }).await?)
        }
        rpc_method::PROJECT_DISMISS_HANDOFF => {
            require_authority_owner(caller_kind, caller_id.as_ref())?;
            let target: project::HandoffTarget = params(p)?;
            if d.deliveries.handling(&target) {
                return Err(no_effect(
                    NoEffect::Refused,
                    "director is handling this report",
                ));
            }
            d.reg.dismiss_handoff(&target).map_err(refused)?;
            d.publish_row(&target.authority.lead_id);
            ok(())
        }
        rpc_method::PROJECT_ACK_UPDATES => topic(p).await,
        rpc_method::PROJECT_NEW_LEAD_REPLIES => {
            let p: NewLeadRepliesParams = params(p)?;
            ok(d.reg.new_lead_replies(&p.root_id).map_err(refused)?)
        }
        rpc_method::PROJECT_SEE_LEAD_REPLIES => {
            let p = params::<project::SeeLeadRepliesParams>(p)?;
            if d.reg.see_lead_replies(&p).map_err(chat_write_error)? {
                // Owner event subscribers refetch the authoritative New state.
                // This ordinary row has no attention payload and doesn't run ntfy.
                d.publish_replayed_row(&p.lead_id);
            }
            ok(Empty::default())
        }
        rpc_method::PROJECT_LEAD_REPLY_HISTORY => {
            ok(d.reg.lead_reply_history(params(p)?).map_err(refused)?)
        }
        rpc_method::CHAT_STATE => {
            let p = params::<ChatStateParams>(p)?;
            ok(d.reg.chat_state(&p).map_err(refused)?)
        }
        rpc_method::CHAT_STATE_V2 => {
            let p = params::<ChatStateParams>(p)?;
            ok(d.reg.chat_state_v2(&p).map_err(refused)?)
        }
        rpc_method::CHAT_SET_PRESENTATION => {
            let p = params::<SetChatPresentationParams>(p)?;
            if d.reg.set_chat_presentation(&p).map_err(chat_write_error)? {
                d.publish_replayed_row(&p.id);
            }
            ok(Empty::default())
        }
        rpc_method::CHAT_SET_BLOCK_SEEN => {
            let p = params::<SetChatBlockSeenParams>(p)?;
            if d.reg.set_chat_block_seen(&p).map_err(chat_write_error)? {
                d.publish_replayed_row(&p.id);
            }
            ok(Empty::default())
        }
        rpc_method::ARTIFACTS_PUBLISH => {
            let creator = caller_id
                .filter(|_| caller_kind == Some(ClientKind::Bridge))
                .ok_or_else(|| refused("only the creator's Demi bridge can publish artifacts"))?;
            caller_agent(d, &creator)?;
            let result = crate::artifacts::Artifacts::publish(d.clone(), creator, params(p)?)
                .await
                .map_err(refused)?;
            ok(result)
        }
        rpc_method::ARTIFACTS_LIST => {
            let p: demi_protocol::artifact::ArtifactListParams = params(p)?;
            let creator = artifact_scope(d, caller_kind, caller_id.as_ref(), p.creator)?;
            let owner_tui = owner && caller_kind == Some(ClientKind::Tui);
            ok(
                crate::artifacts::Artifacts::list(d.clone(), creator, owner, owner_tui)
                    .await
                    .map_err(refused)?,
            )
        }
        rpc_method::ARTIFACTS_REMOVE => {
            if !owner {
                return Err(no_effect(
                    NoEffect::Refused,
                    "only the owner can remove a published artifact",
                ));
            }
            let p: demi_protocol::artifact::ArtifactRemoveParams = params(p)?;
            let creator = artifact_scope(d, caller_kind, caller_id.as_ref(), p.creator)?
                .ok_or_else(|| refused("specify the artifact creator"))?;
            let removed = crate::artifacts::Artifacts::remove_key(d.clone(), creator, p.key)
                .await
                .map_err(refused)?;
            ok(demi_protocol::artifact::ArtifactRemoveResult { removed })
        }
        rpc_method::ARTIFACTS_UNPUBLISH => {
            require_artifact_owner_tui(caller_kind, caller_id.as_ref())?;
            ok(
                crate::artifacts::Artifacts::unpublish(d.clone(), params(p)?)
                    .await
                    .map_err(refused)?,
            )
        }
        rpc_method::BOARDS_THREADS => {
            board_rpc::call(p, |p| d.reg.boards_threads(caller_id.as_ref(), p))
        }
        rpc_method::BOARDS_THREAD => {
            board_rpc::call(p, |p| d.reg.boards_thread(caller_id.as_ref(), p))
        }
        rpc_method::BOARDS_POST => board_rpc::call(p, |p| d.reg.boards_post(caller_id.as_ref(), p)),
        rpc_method::BOARDS_REPOS => {
            board_rpc::call(p, |_: Empty| d.reg.board_repos(caller_id.as_ref()))
        }
        rpc_method::BOARDS_REPO_THREADS => {
            board_rpc::call(p, |p| d.reg.repo_threads(caller_id.as_ref(), p))
        }
        rpc_method::BOARDS_REPO_THREAD => {
            board_rpc::call(p, |p| d.reg.repo_thread(caller_id.as_ref(), p))
        }
        rpc_method::BOARDS_REPO_POST => {
            board_rpc::call(p, |p| d.reg.repo_post(caller_id.as_ref(), p))
        }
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
        rpc_method::DIRECTOR_FRESH => {
            if !owner || caller_kind != Some(ClientKind::Tui) {
                return Err(no_effect(
                    NoEffect::Refused,
                    "only the owner TUI can start a fresh conversation",
                ));
            }
            let p: demi_protocol::conversation::FreshParams = params(p)?;
            let _guard = d.fence_replacement(&p.id).await.map_err(refused)?;
            if let Some(receipt) = d.reg.fresh_receipt(&p).map_err(refused)? {
                return ok(receipt);
            }
            let target = agent(d, &p.id)?;
            if !target.is_root_director() {
                return Err(no_effect(NoEffect::Refused, "not a director conversation"));
            }
            ok(ask(d, &target.id, |reply| Cmd::Fresh { params: p, reply }).await?)
        }
        rpc_method::DIRECTOR_NEW => {
            if !is_owner_client(caller_kind, caller_id.as_ref()) {
                return Err(refused("only the owner can replace the primary director"));
            }
            ok(d.new_director().await.map_err(refused)?)
        }
        rpc_method::DIRECTOR_PRIOR_SESSIONS => {
            let Some(id) = caller_id.filter(|_| caller_kind == Some(ClientKind::Bridge)) else {
                return Err(refused("prior sessions require a director bridge"));
            };
            let director = caller_agent(d, &id)?;
            if !director.is_root_director() {
                return Err(refused("prior sessions require a director bridge"));
            }
            let request = params(p)?;
            let d = d.clone();
            ok(tokio::task::spawn_blocking(move || {
                crate::history::prior_sessions(&d, &director, request)
            })
            .await
            .map_err(|_| refused("prior session lookup failed"))?
            .map_err(refused)?)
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
                .map(|a| {
                    if owner {
                        d.owner_row(a)
                    } else {
                        visible_row(d, caller_id.as_ref(), a)
                    }
                })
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
        rpc_method::AGENTS_GET => {
            let p: IdParams = params(p)?;
            let rec = visible_agent(d, caller_id.as_ref(), &p.id)?;
            // Like `requests.list`, an identity-bound caller sees request
            // bodies only for its descendants; the row (and its count) stays.
            // Consistency for the native tools, not an access control.
            let requests = match &caller_id {
                Some(caller) if !is_in_subtree(d, caller, &p.id, false)? => Vec::new(),
                _ => visible_requests(d, caller_id.as_ref(), &p.id)?,
            };
            ok(AgentDetail {
                row: if owner {
                    d.owner_row(&rec)
                } else {
                    visible_row(d, caller_id.as_ref(), &rec)
                }
                .map_err(refused)?,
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
            ok(if owner {
                d.owner_row(&rec)
            } else {
                visible_row(d, caller_id.as_ref(), &rec)
            }
            .map_err(refused)?)
        }
        rpc_method::AGENTS_SPAWN => {
            let spec: SpawnSpec = params(p)?;
            ok(d.spawn(spec, caller_id.as_ref()).await.map_err(refused)?)
        }
        rpc_method::AGENTS_SEND => {
            let fenced_human = owner && p.get("authority").is_some_and(|value| !value.is_null());
            let p: SendParams = params(p)?;
            authorize_target(d, caller_id.as_ref(), &p.id, "send to", true)?;
            let text = attribute_message(d, caller_id.as_ref(), &p.id, p.text).await?;
            let mode = p.mode;
            let origin = caller_origin(d, caller_id.as_ref())?;
            ok(ask(d, &p.id, |reply| Cmd::Send {
                fenced_human,
                conversation_generation: p.conversation_generation.or(implicit_send_generation),
                text,
                mode,
                origin,
                reply,
            })
            .await?)
        }
        rpc_method::AGENTS_SEND_READY => {
            ok(send_ready::check(d, caller_id.as_ref(), params::<SendReadyParams>(p)?).await?)
        }
        rpc_method::AGENTS_CLEANUP_PLAN => ok(cleanup::plan(
            d,
            caller_id.as_ref(),
            params::<IdParams>(p)?.id,
        )?),
        rpc_method::ATTACHMENTS_BEGIN_PROJECT => {
            require_attachment_owner(caller_kind, caller_id.as_ref())?;
            if !d.cfg.harness.supports_lightweight() {
                return Err(refused("New project unavailable"));
            }
            let p: attachment::ProjectAttachmentBeginParams = params(p)?;
            ok(crate::attachments::Hub::job(d.clone(), |d| {
                crate::attachments::Hub::project_begin(d, p)
            })
            .await
            .map_err(refused)?)
        }
        rpc_method::ATTACHMENTS_RETAIN_PROJECTS => {
            require_attachment_owner(caller_kind, caller_id.as_ref())?;
            let drafts: Vec<attachment::AttachmentDraft> = params(p)?;
            ok(crate::attachments::Hub::job(d.clone(), |d| {
                crate::attachments::Hub::retain_projects(d, drafts)
            })
            .await
            .map_err(refused)?)
        }
        rpc_method::ATTACHMENTS_BEGIN => {
            require_attachment_owner(caller_kind, caller_id.as_ref())?;
            let params: AttachmentBeginParams = params(p)?;
            let id = params.draft.id.clone();
            ok(ask(d, &id, |reply| Cmd::BeginAttachments { params, reply }).await?)
        }
        rpc_method::ATTACHMENTS_WRITE => {
            require_attachment_owner(caller_kind, caller_id.as_ref())?;
            let p: AttachmentWriteParams = params(p)?;
            crate::attachments::Hub::job(d.clone(), |d| crate::attachments::Hub::write(d, p))
                .await
                .map_err(refused)?;
            ok(json!({}))
        }
        rpc_method::ATTACHMENTS_COMMIT => {
            require_attachment_owner(caller_kind, caller_id.as_ref())?;
            let p: AttachmentBatch = params(p)?;
            ok(
                crate::attachments::Hub::job(d.clone(), |d| crate::attachments::Hub::commit(d, p))
                    .await
                    .map_err(refused)?,
            )
        }
        rpc_method::ATTACHMENTS_CANCEL => {
            require_attachment_owner(caller_kind, caller_id.as_ref())?;
            let p: AttachmentBatch = params(p)?;
            crate::attachments::Hub::job(d.clone(), |d| crate::attachments::Hub::cancel(d, p))
                .await
                .map_err(refused)?;
            ok(json!({}))
        }
        rpc_method::ATTACHMENTS_SEND => {
            require_attachment_owner(caller_kind, caller_id.as_ref())?;
            let params: AttachmentSendParams = params(p)?;
            let id = params.draft.id.clone();
            ok(ask(d, &id, |reply| Cmd::SendAttachments { params, reply }).await?)
        }
        rpc_method::AGENTS_RESULT => {
            let p: ResultParams = params(p)?;
            visible_agent(d, caller_id.as_ref(), &p.id)?;
            let result = if caller_id.is_some() {
                d.reg.result_visible(&p.id, p.full, caller_id.as_ref())
            } else {
                d.reg.result(&p.id, p.full)
            };
            ok(result.map_err(refused)?)
        }
        rpc_method::AGENTS_COMMANDS => {
            let p: IdParams = params(p)?;
            visible_agent(d, caller_id.as_ref(), &p.id)?;
            ok(ask(d, &p.id, |reply| Cmd::Commands { reply }).await?)
        }
        rpc_method::AGENTS_COMPACT => {
            let EligibleParams {
                target: p,
                require_eligible,
            }: EligibleParams<CompactParams> = params(p)?;
            require_tree_owner(require_eligible, caller_kind, caller_id.as_ref())?;
            authorize_self_or_descendant(d, caller_id.as_ref(), &p.id, "compact")?;
            let conversation_generation = tui_conversation_generation(
                p.conversation_generation,
                caller_kind,
                caller_id.as_ref(),
            );
            ok(
                ask_eligible(d, &p.id, require_eligible, |reply| Cmd::Compact {
                    instructions: p.instructions,
                    conversation_generation,
                    reply,
                })
                .await?,
            )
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
            let conversation_generation = tui_conversation_generation(
                p.conversation_generation,
                caller_kind,
                caller_id.as_ref(),
            );
            ok(ask(d, &p.id, |reply| Cmd::Configure {
                model: p.model,
                thinking: p.thinking,
                conversation_generation,
                reply,
            })
            .await?)
        }
        rpc_method::AGENTS_MODELS => {
            let p: IdParams = params(p)?;
            visible_agent(d, caller_id.as_ref(), &p.id)?;
            ok(ask(d, &p.id, |reply| Cmd::Models { reply }).await?)
        }
        rpc_method::AGENTS_SCOPED_MODELS => {
            let p: IdParams = params(p)?;
            visible_agent(d, caller_id.as_ref(), &p.id)?;
            ok(crate::delivery::scoped_models(d, &p.id)
                .await
                .map_err(refused)?)
        }
        rpc_method::AGENTS_CONTROL => {
            let p: AgentControlParams = params(p)?;
            authorize_self_or_descendant(d, caller_id.as_ref(), &p.id, "control")?;
            if matches!(
                p.action,
                demi_protocol::control::AgentControl::CopyAssistantText
                    | demi_protocol::control::AgentControl::ExportHtml { .. }
                    | demi_protocol::control::AgentControl::GetSessionName
            ) {
                require_history_access(d, caller_id.as_ref(), &p.id)?;
            }
            let conversation_generation = tui_conversation_generation(
                p.conversation_generation,
                caller_kind,
                caller_id.as_ref(),
            );
            ok(ask(d, &p.id, |reply| Cmd::Control {
                action: p.action,
                conversation_generation,
                reply,
            })
            .await?)
        }
        rpc_method::AGENTS_INTERRUPT => {
            let EligibleParams {
                target: p,
                require_eligible,
            }: EligibleParams<InterruptParams> = params(p)?;
            require_tree_owner(require_eligible, caller_kind, caller_id.as_ref())?;
            authorize_target(d, caller_id.as_ref(), &p.id, "interrupt", false)?;
            let conversation_generation = tui_conversation_generation(
                p.conversation_generation,
                caller_kind,
                caller_id.as_ref(),
            );
            ok(
                ask_eligible(d, &p.id, require_eligible, |reply| Cmd::Interrupt {
                    conversation_generation,
                    reply,
                })
                .await?,
            )
        }
        rpc_method::AGENTS_DEQUEUE => {
            let p: IdParams = params(p)?;
            if caller_id.is_some() {
                return Err(refused("only the owner can dequeue queued messages"));
            }
            ok(ask(d, &p.id, |reply| Cmd::Dequeue { reply }).await?)
        }
        rpc_method::PROJECT_RECOVER_HELD_STATUS => {
            require_authority_owner(caller_kind, caller_id.as_ref())?;
            let p: demi_protocol::project::ProjectRecoverHeldParams = params(p)?;
            ok(d.reg.held_recovery_status(&p).map_err(refused)?)
        }
        rpc_method::PROJECT_RECOVER_HELD => {
            require_authority_owner(caller_kind, caller_id.as_ref())?;
            let p: demi_protocol::project::ProjectRecoverHeldParams = params(p)?;
            let id = p.id.clone();
            ok(ask(d, &id, |reply| Cmd::RecoverHeld { params: p, reply }).await?)
        }
        rpc_method::AGENTS_STOP => {
            let p: StopParams = params(p)?;
            authorize_target(d, caller_id.as_ref(), &p.id, "stop", false)?;
            let conversation_generation = tui_conversation_generation(
                p.conversation_generation,
                caller_kind,
                caller_id.as_ref(),
            );
            ask(d, &p.id, |reply| Cmd::Stop {
                mode: p.mode,
                conversation_generation,
                reply,
            })
            .await?;
            ok(json!({}))
        }
        rpc_method::AGENTS_PARK_IDLE => {
            let p: IdParams = params(p)?;
            require_tree_owner(true, caller_kind, caller_id.as_ref())?;
            ask_eligible(d, &p.id, true, |reply| Cmd::Stop {
                mode: StopMode::Park,
                conversation_generation: None,
                reply,
            })
            .await?;
            ok(json!({}))
        }
        rpc_method::AGENTS_UNPARK => {
            let p: IdParams = params(p)?;
            require_tree_owner(true, caller_kind, caller_id.as_ref())?;
            ok(ask_eligible(d, &p.id, true, |reply| Cmd::Unpark { reply }).await?)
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
            let EligibleParams {
                target: p,
                require_eligible,
            }: EligibleParams<ResumeParams> = params(p)?;
            require_tree_owner(require_eligible, caller_kind, caller_id.as_ref())?;
            authorize_self_or_descendant(d, caller_id.as_ref(), &p.id, "resume")?;
            let repair = !require_eligible && p.repair && owner;
            if (p.review_writer && !repair)
                || (p.confirm_writer_stopped.is_some() && !p.review_writer)
            {
                return Err(no_effect(
                    NoEffect::Refused,
                    "writer review requires a targeted owner Resume",
                ));
            }
            let result = ask_eligible(d, &p.id, require_eligible, |reply| Cmd::Resume {
                owner,
                repair,
                confirm: p.confirm_writer_stopped,
                reply,
            })
            .await?;
            // An older client decodes {} as success. Never let it mistake a
            // review (no launch) for an accepted Resume.
            if !p.review_writer && result.writer_review.is_some() {
                return Err(no_effect(
                    NoEffect::Refused,
                    "previous boot needs owner confirmation; update Demi and use targeted Resume",
                ));
            }
            ok(result)
        }
        rpc_method::WORKSPACES_DIFF => {
            let p: IdParams = params(p)?;
            let agent = visible_agent(d, caller_id.as_ref(), &p.id)?;
            ok(d.workspace_diff(&agent)
                .await
                .map_err(refused)?
                .ok_or_else(|| refused(format!("agent {} has no workspace", p.id)))?)
        }
        rpc_method::WORKSPACES_UNLANDED_REVIEW_TARGET => {
            if !is_owner_client(caller_kind, caller_id.as_ref()) {
                return Err(refused("external review target verification is owner-only"));
            }
            let p: demi_protocol::workspace::ReviewTargetParams = params(p)?;
            let agent = agent(d, &p.id)?;
            ok(d.review_target(&agent, p.existing_workspace)
                .await
                .map_err(refused)?)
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
            let cache_warning = d
                .forget_workspace(&workspace, p.delete_dir, None)
                .await
                .map_err(refused)?;
            ok(ForgetWorkspaceResult {
                path: workspace.path,
                cache_warning,
            })
        }
        rpc_method::ATTACH_BEGIN => {
            let p: AttachBeginParams = params(p)?;
            authorize_self_or_descendant(d, caller_id.as_ref(), &p.id, "attach to")?;
            require_history_access(d, caller_id.as_ref(), &p.id)?;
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
            require_history_access(d, caller_id.as_ref(), &rec.id)?;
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
            if let (Some(caller), Some(root)) = (&caller_id, &root)
                && !d
                    .reg
                    .coordination
                    .can_read(&d.reg, Some(caller), root)
                    .map_err(refused)?
            {
                return Err(no_effect(
                    NoEffect::Refused,
                    "the owner is handling this project directly",
                ));
            }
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
                    if d.reg
                        .coordination
                        .can_read(&d.reg, caller_id.as_ref(), &id)
                        .map_err(refused)?
                    {
                        requests.extend(visible_requests(d, caller_id.as_ref(), &id)?);
                    }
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
            if !may_see_request(d, caller_id.as_ref(), &p.request_id).map_err(refused)? {
                return Err(no_effect(
                    NoEffect::Refused,
                    "this request stays with the owner",
                ));
            }
            if matches!(state, RequestState::Answered | RequestState::Answering) {
                return Err(refused("already answered"));
            }
            if state != RequestState::Open {
                return Err(refused(format!("request is {state}")));
            }
            let outcome = if is_owner_client(caller_kind, caller_id.as_ref()) {
                confirmed_outcome(&req, &p.response)
            } else {
                None
            };
            let (request_id, native_id, response) = (p.request_id, req.native_id, p.response);
            ask(d, &req.agent_id, |reply| Cmd::Respond {
                request_id,
                native_id,
                response,
                outcome,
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
        read_rpc_line(reader).await
    }

    async fn read_rpc_line<T: DeserializeOwned>(reader: &mut BufReader<UnixStream>) -> T {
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

    async fn stage_test_artifact(d: &Daemon, creator: &AgentId) {
        let mut env = std::collections::BTreeMap::new();
        d.artifacts.stage_env(creator, &mut env).await;
        let key = std::path::Path::new(&env[demi_protocol::env::ARTIFACT_STAGE]).join("test");
        std::fs::create_dir(&key).unwrap();
        std::fs::write(key.join("index.html"), "<p>test</p>").unwrap();
    }

    #[tokio::test]
    async fn unpublish_is_owner_tui_only_and_pins_the_creator_key_and_edition() {
        use crate::daemon::test_support::{director_record, record, scratch_daemon};
        use demi_protocol::artifact::{
            ARTIFACT_UNPUBLISH_CAPABILITY, ArtifactPublication, ArtifactStatus,
            ArtifactUnpublishParams, ArtifactUnpublishScope,
        };

        let (temp, mut d) = scratch_daemon();
        Arc::get_mut(&mut d).unwrap().artifacts = crate::artifacts::Artifacts::test_with_store(
            &temp.path().join("artifacts"),
            ArtifactStatus::Ready,
        );
        let root = director_record("00000000000000000000000000".into());
        let mut worker = record("00000000000000000000000001".into());
        worker.parent_id = Some(root.id.clone());
        worker.spec.parent_id = worker.parent_id.clone();
        for creator in [&root, &worker] {
            d.reg.insert_agent(creator).unwrap();
            stage_test_artifact(&d, &creator.id).await;
        }

        let req =
            |method, params| json!({"jsonrpc":"2.0", "id":1, "method":method, "params":params});
        let handshake = |client, agent_id: Option<&AgentId>| {
            req(
                rpc_method::HELLO,
                json!({"client": client, "protocolVersion": PROTOCOL_VERSION, "agentId": agent_id}),
            )
        };
        let publish = || {
            req(
                rpc_method::ARTIFACTS_PUBLISH,
                json!({
                    "key":"test", "title":"Test", "entry":"index.html", "files":["index.html"]
                }),
            )
        };
        let list = |creator: &AgentId| req(rpc_method::ARTIFACTS_LIST, json!({"creator":creator}));
        let unpublish =
            |p: &ArtifactUnpublishParams| req(rpc_method::ARTIFACTS_UNPUBLISH, json!(p));
        let has_capability = |hello: &Value| {
            hello["capabilities"]
                .as_array()
                .unwrap()
                .contains(&json!(ARTIFACT_UNPUBLISH_CAPABILITY))
        };
        let (root_task, mut root_bridge) =
            connected_rpc(d.clone(), temp.path().join("root.sock")).await;
        assert!(!has_capability(
            &rpc(&mut root_bridge, handshake("bridge", Some(&root.id)))
                .await
                .result
                .unwrap()
        ));
        assert!(
            rpc(&mut root_bridge, publish()).await.result.unwrap()["receipt"]
                .get("publication")
                .is_none()
        );
        let (bridge_task, mut bridge) =
            connected_rpc(d.clone(), temp.path().join("bridge.sock")).await;
        assert!(!has_capability(
            &rpc(&mut bridge, handshake("bridge", Some(&worker.id)))
                .await
                .result
                .unwrap()
        ));
        let first = rpc(&mut bridge, publish()).await.result.unwrap();
        assert!(first["receipt"].get("publication").is_none());
        let (tui_task, mut owner) = connected_rpc(d.clone(), temp.path().join("tui.sock")).await;
        assert!(has_capability(
            &rpc(&mut owner, handshake("tui", None))
                .await
                .result
                .unwrap()
        ));
        let first_list = rpc(&mut owner, list(&worker.id)).await.result.unwrap();
        let first_publication: ArtifactPublication =
            serde_json::from_value(first_list["receipts"][0]["publication"].clone()).unwrap();
        let mut target = ArtifactUnpublishParams {
            creator: worker.id.clone(),
            key: "test".into(),
            publication: first_publication.clone(),
            scope: worker.id.clone(),
            scope_kind: ArtifactUnpublishScope::Subtree,
            lineage: vec![worker.id.clone(), root.id.clone()],
        };

        let denied = rpc(&mut bridge, unpublish(&target)).await.error.unwrap();
        assert_eq!(denied.no_effect(), Some(NoEffect::Refused));
        assert!(
            rpc(&mut bridge, list(&worker.id)).await.result.unwrap()["receipts"][0]
                .get("publication")
                .is_none()
        );
        assert!(rpc(&mut bridge, list(&root.id)).await.error.is_some());
        for (idx, (client, agent)) in [
            ("cli", None),
            ("cli", Some(&worker.id)),
            ("tui", Some(&worker.id)),
            ("mcp", Some(&worker.id)),
        ]
        .into_iter()
        .enumerate()
        {
            let (task, mut client_conn) =
                connected_rpc(d.clone(), temp.path().join(format!("other{idx}.sock"))).await;
            assert!(!has_capability(
                &rpc(&mut client_conn, handshake(client, agent))
                    .await
                    .result
                    .unwrap()
            ));
            assert_eq!(
                rpc(&mut client_conn, unpublish(&target))
                    .await
                    .error
                    .unwrap()
                    .no_effect(),
                Some(NoEffect::Refused)
            );
            if client == "cli" {
                let receipt = &rpc(&mut client_conn, list(&worker.id))
                    .await
                    .result
                    .unwrap()["receipts"][0];
                assert!(
                    receipt == &first["receipt"],
                    "legacy receipt shape stays unchanged"
                );
            }
            drop(client_conn);
            task.await.unwrap();
        }

        let second = rpc(&mut bridge, publish()).await.result.unwrap();
        assert_eq!(second["unchanged"], true);
        assert_eq!(first["receipt"], second["receipt"]);
        let mut changed = publish();
        changed["params"]["title"] = json!("Changed");
        assert!(rpc(&mut bridge, changed.clone()).await.error.is_some());
        changed["params"]["execution"] = json!("2bcd8927-83fb-4a0f-9554-7af1725e97d5");
        assert!(rpc(&mut bridge, changed).await.error.is_some());
        target.publication.edition += 1;
        assert_eq!(
            rpc(&mut owner, unpublish(&target)).await.result.unwrap(),
            json!("stale")
        );
        let current = rpc(&mut owner, list(&worker.id)).await.result.unwrap();
        let current: ArtifactPublication =
            serde_json::from_value(current["receipts"][0]["publication"].clone()).unwrap();
        assert!(
            current.instance == first_publication.instance,
            "replacement preserves instance"
        );
        assert_eq!(current, first_publication);
        assert!(
            !second["receipt"]["url"]
                .as_str()
                .unwrap()
                .contains(&current.instance)
        );
        target.publication = current;
        target.scope = root.id.clone();
        assert_eq!(
            rpc(&mut owner, unpublish(&target)).await.result.unwrap(),
            json!("scope_changed")
        );
        target.scope = worker.id.clone();
        assert_eq!(
            rpc(&mut owner, unpublish(&target)).await.result.unwrap(),
            json!("removed")
        );
        assert_eq!(
            rpc(&mut owner, unpublish(&target)).await.result.unwrap(),
            json!("stale")
        );
        assert!(
            rpc(&mut owner, list(&worker.id)).await.result.unwrap()["receipts"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            rpc(&mut owner, list(&root.id)).await.result.unwrap()["receipts"]
                .as_array()
                .unwrap()
                .len(),
            1
        );

        let recreated = rpc(&mut bridge, publish()).await.result.unwrap();
        assert!(
            recreated["receipt"]["url"] != first["receipt"]["url"],
            "recreation changes URL"
        );
        let recreated_list = rpc(&mut owner, list(&worker.id)).await.result.unwrap();
        assert_eq!(
            recreated_list["receipts"][0]["publication"]["edition"],
            first_publication.edition
        );
        target.publication = first_publication;
        assert_eq!(
            rpc(&mut owner, unpublish(&target)).await.result.unwrap(),
            json!("stale")
        );

        // An admitted project unpublish fences replacement the same way as
        // legacy Mutate. A replacement already in flight gives no effect.
        target.publication =
            serde_json::from_value(recreated_list["receipts"][0]["publication"].clone()).unwrap();
        let permits = admit_rpc(
            &d,
            rpc_method::ARTIFACTS_UNPUBLISH,
            &json!(target),
            None,
            Some(ClientKind::Tui),
        )
        .unwrap();
        assert_eq!(permits[0].leads(), std::slice::from_ref(&worker.id));
        assert!(d.reg.coordination.replace(&d.reg, &root.id).is_err());
        drop(permits);

        let root_list = rpc(&mut owner, list(&root.id)).await.result.unwrap();
        let general = ArtifactUnpublishParams {
            creator: root.id.clone(),
            scope: root.id.clone(),
            scope_kind: ArtifactUnpublishScope::General,
            lineage: vec![root.id.clone()],
            publication: serde_json::from_value(root_list["receipts"][0]["publication"].clone())
                .unwrap(),
            key: "test".into(),
        };
        let replacement = d.reg.coordination.replace(&d.reg, &root.id).unwrap();
        let error = rpc(&mut owner, unpublish(&target)).await.error.unwrap();
        assert_eq!(error.no_effect(), Some(NoEffect::Refused));
        assert!(error.message.contains("coordination is changing"));

        // Commit actual replacement: the worker's root changes and the
        // original director becomes a standalone worker at the same ID.
        let next = director_record("00000000000000000000000002".into());
        d.reg.replace_director(&root.id, &next, None, None).unwrap();
        drop(replacement);
        for stale_scope in [&target, &general] {
            assert_eq!(
                rpc(&mut owner, unpublish(stale_scope))
                    .await
                    .result
                    .unwrap(),
                json!("scope_changed")
            );
        }
        assert!(
            rpc(&mut owner, list(&root.id)).await.result.unwrap() == root_list,
            "retired General publication remains intact"
        );
        assert!(
            rpc(&mut owner, list(&worker.id)).await.result.unwrap() == recreated_list,
            "reparented worker publication remains intact"
        );
        let new_scope = ArtifactUnpublishParams {
            scope_kind: ArtifactUnpublishScope::Subtree,
            ..general
        };
        assert_eq!(
            rpc(&mut owner, unpublish(&new_scope)).await.result.unwrap(),
            json!("removed")
        );
        assert!(
            rpc(
                &mut bridge,
                req(rpc_method::ARTIFACTS_REMOVE, json!({"key":"test"}))
            )
            .await
            .error
            .is_some()
        );
        assert_eq!(
            rpc(
                &mut owner,
                req(
                    rpc_method::ARTIFACTS_REMOVE,
                    json!({"key":"test", "creator":worker.id})
                )
            )
            .await
            .result
            .unwrap(),
            json!({"removed":true})
        );

        drop((owner, bridge, root_bridge));
        for task in [tui_task, bridge_task, root_task] {
            task.await.unwrap();
        }
    }

    #[tokio::test]
    async fn owner_tui_unpublish_requires_a_request_and_ready_store() {
        use crate::daemon::test_support::{record, scratch_daemon};
        use demi_protocol::artifact::ArtifactStatus;

        let (temp, mut d) = scratch_daemon();
        let id = record("00000000000000000000000001".into());
        d.reg.insert_agent(&id).unwrap();
        let root = temp.path().join("artifacts");
        Arc::get_mut(&mut d).unwrap().artifacts =
            crate::artifacts::Artifacts::test_with_store(&root, ArtifactStatus::Ready);
        stage_test_artifact(&d, &id.id).await;
        let publish = call(
            &d,
            rpc_method::ARTIFACTS_PUBLISH,
            json!({
                "key":"test", "title":"Test", "entry":"index.html", "files":["index.html"]
            }),
            Some(id.id.clone()),
            Some(ClientKind::Bridge),
        )
        .await
        .unwrap();
        let list = async |d: &Arc<Daemon>| {
            call(
                d,
                rpc_method::ARTIFACTS_LIST,
                json!({}),
                None,
                Some(ClientKind::Tui),
            )
            .await
            .unwrap()
        };
        let publication = list(&d).await["receipts"][0]["publication"].clone();
        assert!(publication.is_object());
        let unpublish = json!({
            "creator": id.id, "key":"test", "publication":publication, "scope":id.id,
            "scope_kind":"subtree", "lineage":[id.id]
        });
        let (task, mut owner) = connected_rpc(d.clone(), temp.path().join("notice.sock")).await;
        assert!(
            rpc(
                &mut owner,
                json!({
                    "jsonrpc":"2.0", "id":1, "method":rpc_method::HELLO,
                    "params":{"client":"tui", "protocolVersion":PROTOCOL_VERSION}
                })
            )
            .await
            .result
            .is_some()
        );
        let mut notice = serde_json::to_vec(&json!({
            "jsonrpc":"2.0", "method":rpc_method::ARTIFACTS_UNPUBLISH, "params":unpublish
        }))
        .unwrap();
        notice.push(b'\n');
        owner.get_mut().write_all(&notice).await.unwrap();
        drop(owner);
        task.await.unwrap();
        // Let any wrongly admitted detached mutation finish before inspecting.
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            while Arc::strong_count(&d) > 1 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert!(
            list(&d).await["receipts"][0]["publication"] == publication,
            "notification cannot unpublish"
        );
        for status in [ArtifactStatus::Off, ArtifactStatus::Unavailable] {
            Arc::get_mut(&mut d).unwrap().artifacts =
                crate::artifacts::Artifacts::test_with_store(&root, status);
            let listing = list(&d).await;
            assert_eq!(listing["status"], json!(status));
            let receipt = &listing["receipts"][0];
            assert_eq!(receipt["key"], publish["receipt"]["key"]);
            assert!(receipt.get("publication").is_none());
            let result = call(
                &d,
                rpc_method::ARTIFACTS_UNPUBLISH,
                unpublish.clone(),
                None,
                Some(ClientKind::Tui),
            )
            .await;
            assert_eq!(result.unwrap(), json!("unavailable"));
        }
    }

    #[tokio::test]
    async fn actor_dispatch_failure_is_distinct_from_lost_reply_on_the_wire() {
        use crate::agent::Boot;
        use crate::daemon::test_support::{install_handle, record, scratch_daemon};
        use demi_protocol::daemon::Disposition;

        let (temp, d) = scratch_daemon();
        let target = record("send-target".into());
        let (server, mut client) = connected_rpc(d.clone(), temp.path().join("send.sock")).await;
        let hello = rpc(
            &mut client,
            json!({"jsonrpc":"2.0", "id":0, "method":rpc_method::HELLO,
                "params":{"client":"tui", "protocolVersion":PROTOCOL_VERSION}}),
        )
        .await;
        assert!(hello.error.is_none());
        let send = |id| {
            json!({"jsonrpc":"2.0", "id":id, "method":rpc_method::AGENTS_SEND,
                "params":{"id":target.id, "text":"owner text"}})
        };

        let missing = rpc(&mut client, send(1)).await.error.unwrap();
        assert_eq!(missing.code, RpcError::REFUSED);
        assert_eq!(missing.no_effect, Some(NoEffect::NotAttempted));
        d.reg.insert_agent(&target).unwrap();

        let (tx, rx) = mpsc::unbounded_channel();
        let mut handle = crate::agent::start(d.clone(), target.id.clone(), Boot::Dormant);
        handle.tx = tx;
        install_handle(&d, target.id.clone(), handle.clone());
        drop(rx);
        let closed = rpc(&mut client, send(2)).await.error.unwrap();
        assert_eq!(closed.code, RpcError::REFUSED);
        assert_eq!(closed.message, "agent task ended");
        assert_eq!(closed.no_effect, Some(NoEffect::NotAttempted));

        let (tx, mut rx) = mpsc::unbounded_channel();
        handle.tx = tx;
        install_handle(&d, target.id.clone(), handle);
        for (id, outcome) in [
            (3, None),
            (4, Some(Err(closed.message.clone()))),
            (
                5,
                Some(Err("panel job in progress or outcome unknown".into())),
            ),
            (6, Some(Ok(Disposition::Sent))),
        ] {
            let expect_receipt = matches!(outcome, Some(Ok(_)));
            let expected_message = outcome
                .as_ref()
                .and_then(|result| result.as_ref().err())
                .unwrap_or(&closed.message)
                .clone();
            let (response, ()) = tokio::join!(rpc(&mut client, send(id)), async {
                let cmd = tokio::time::timeout(std::time::Duration::from_secs(3), rx.recv())
                    .await
                    .expect("expected to receive the input")
                    .unwrap();
                let Cmd::Rpc {
                    command,
                    require_eligible: false,
                    rejected,
                } = cmd
                else {
                    panic!("expected ordinary actor RPC admission");
                };
                let Cmd::Send { text, reply, .. } = *command else {
                    panic!("expected a send command");
                };
                drop(rejected);
                assert_eq!(text, "owner text");
                if let Some(outcome) = outcome {
                    reply.send(outcome).unwrap();
                }
                // Otherwise drop the actor's reply after it received the command.
            });
            if expect_receipt {
                assert_eq!(response.result.unwrap(), json!("sent"));
            } else {
                let error = response.error.unwrap();
                assert_eq!(error.code, closed.code);
                assert_eq!(error.message, expected_message);
                assert_eq!(error.no_effect(), None);
            }
        }

        drop(client);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn actor_panel_refusals_have_evidence_on_the_wire() {
        use crate::daemon::test_support::{record, scratch_daemon};
        use demi_protocol::agent::Lifecycle;

        let (temp, d) = scratch_daemon();
        let mut target = record("panel-target".into());
        target.lifecycle = Lifecycle::Interrupted { reason: None };
        d.reg.insert_agent(&target).unwrap();
        d.reg.insert_launch(&target.id, 1).unwrap();
        assert!(
            d.reg
                .begin_panel_intent(&target.id, 1, "pending-job")
                .unwrap()
        );
        let mut attached = record("attached-target".into());
        attached.lifecycle = Lifecycle::Attached;
        d.reg.insert_agent(&attached).unwrap();
        // The fixture has no zmx command, so the watcher cannot conclude
        // the attached writer exited. The existing active lease stays intact.
        let mut lease = crate::attach::Lease::new(&d.cfg, &attached, false);
        lease.status.state = demi_protocol::attach::LeaseState::Attached;
        d.reg.save_lease(&attached.id, &lease).unwrap();
        let (server, mut client) = connected_rpc(d.clone(), temp.path().join("panel.sock")).await;
        assert!(
            rpc(
                &mut client,
                json!({"jsonrpc":"2.0", "id":0, "method":rpc_method::HELLO,
                "params":{"client":"tui", "protocolVersion":PROTOCOL_VERSION}}),
            )
            .await
            .error
            .is_none()
        );

        for (index, (method, params, code, message)) in [
            (
                rpc_method::AGENTS_SEND,
                json!({"id":target.id, "text":"owner text"}),
                RpcError::REFUSED,
                "panel job in progress or outcome unknown",
            ),
            (
                rpc_method::AGENTS_RESUME,
                json!({"id":target.id}),
                RpcError::REFUSED,
                "panel job in progress or outcome unknown",
            ),
            // Eligible to resume, but the panel still refuses it. A Tree
            // request cannot use the owner-only repair exception.
            (
                rpc_method::AGENTS_RESUME,
                json!({"id":target.id, "repair":true, "requireEligible":true}),
                RpcError::REFUSED,
                "panel job in progress or outcome unknown",
            ),
            (
                rpc_method::AGENTS_STOP,
                json!({"id":target.id, "mode":"park"}),
                RpcError::REFUSED,
                "panel job in progress or outcome unknown; settle or stop its writer",
            ),
            (
                rpc_method::ATTACH_BEGIN,
                json!({"id":target.id}),
                RpcError::ATTACH_NOT_ADMITTED,
                "panel job in progress or outcome unknown; settle or stop its writer",
            ),
            (
                rpc_method::ATTACH_RELEASE,
                json!({"id":target.id}),
                RpcError::ATTACH_NO_ACTIVE_LEASE,
                "no active attach lease",
            ),
            (
                rpc_method::AGENTS_SEND,
                json!({"id":attached.id, "text":"owner text"}),
                RpcError::REFUSED,
                "attach lease owns the session",
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let response = rpc(
                &mut client,
                json!({"jsonrpc":"2.0", "id":index + 1, "method":method, "params":params}),
            )
            .await;
            let error = response.error.expect(method);
            assert_eq!(error.code, code, "{method}");
            assert_eq!(error.message, message, "{method}");
            assert_eq!(error.no_effect, Some(NoEffect::Refused), "{method}");
        }
        assert_eq!(
            d.reg.require_agent(&target.id).unwrap().lifecycle,
            target.lifecycle
        );
        assert!(d.reg.held_prompts(&target.id).unwrap().is_empty());
        assert!(d.reg.queue().unwrap().is_empty());
        assert!(d.reg.lease(&target.id).unwrap().is_none());
        assert!(d.reg.lease(&attached.id).unwrap().unwrap().active());
        assert_eq!(d.reg.panel_intent().unwrap().unwrap().2, "pending-job");
        drop(client);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn direct_lifecycle_refusals_have_positive_evidence_on_the_wire() {
        use crate::daemon::test_support::{record, scratch_daemon};
        use demi_protocol::agent::{Lifecycle, Role};

        let (temp, d) = scratch_daemon();
        let mut director = record("director".into());
        director.role = Role::Director;
        director.spec.role = Role::Director;
        director.lifecycle = Lifecycle::Queued;
        d.reg.insert_agent(&director).unwrap();
        let mut repair = record("repair-target".into());
        repair.role = Role::Director;
        repair.spec.role = Role::Director;
        repair.lifecycle = Lifecycle::Interrupted { reason: None };
        d.reg.insert_agent(&repair).unwrap();
        d.reg.insert_launch(&repair.id, 1).unwrap();
        assert!(
            d.reg
                .begin_panel_intent(&repair.id, 1, "pending-job")
                .unwrap()
        );

        let (server, mut client) = connected_rpc(d.clone(), temp.path().join("stop.sock")).await;
        assert!(
            rpc(
                &mut client,
                json!({"jsonrpc":"2.0", "id":0, "method":rpc_method::HELLO,
                    "params":{"client":"tui", "protocolVersion":PROTOCOL_VERSION}}),
            )
            .await
            .error
            .is_none()
        );
        for (index, (method, params, code, message, evidence)) in [
            (
                rpc_method::AGENTS_STOP,
                json!({"id":director.id, "mode":"park"}),
                RpcError::REFUSED,
                "directors never park; use `demi agent stop --kill <director>` only when you intend to stop one",
                Some(NoEffect::Refused),
            ),
            (
                rpc_method::AGENTS_RESUME,
                json!({"id":director.id}),
                RpcError::REFUSED,
                "the agent is not stopped",
                Some(NoEffect::Refused),
            ),
            (
                rpc_method::AGENTS_RESUME,
                json!({"id":director.id, "requireEligible":true}),
                RpcError::NOT_ELIGIBLE,
                "agent is no longer interrupted or rate-limited with no live writer",
                None,
            ),
            (
                rpc_method::AGENTS_STOP,
                json!({"id":repair.id, "mode":"park"}),
                RpcError::REFUSED,
                "panel job in progress or outcome unknown; settle or stop its writer",
                Some(NoEffect::Refused),
            ),
            (
                rpc_method::AGENTS_RESUME,
                json!({"id":repair.id, "repair":true}),
                RpcError::REFUSED,
                "panel job lacks settlement or exact writer proof",
                None,
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let response = rpc(
                &mut client,
                json!({"jsonrpc":"2.0", "id":index + 1, "method":method, "params":params}),
            )
            .await;
            let error = response.error.expect(method);
            assert_eq!(error.code, code, "{method}");
            assert_eq!(error.message, message, "{method}");
            assert_eq!(error.no_effect, evidence, "{method}");
        }
        for target in [&director, &repair] {
            let current = d.reg.require_agent(&target.id).unwrap();
            assert_eq!(current.lifecycle, target.lifecycle);
            assert!(current.stop_intent.is_none());
            assert!(d.reg.held_prompts(&target.id).unwrap().is_empty());
        }
        assert!(d.reg.queue().unwrap().is_empty());
        assert!(d.reg.latest_launch(&director.id).unwrap().is_none());
        assert_eq!(d.reg.latest_launch(&repair.id).unwrap().unwrap().n, 1);
        assert_eq!(d.reg.panel_intent().unwrap().unwrap().2, "pending-job");
        drop(client);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn guarded_tree_skip_keeps_its_code_and_owner_denial_has_evidence() {
        use crate::daemon::test_support::{record, scratch_daemon};

        let (temp, d) = scratch_daemon();
        let worker = record("parked-worker".into());
        d.reg.insert_agent(&worker).unwrap();
        for (socket, caller) in [("bound.sock", Some(&worker.id)), ("owner.sock", None)] {
            let (server, mut client) = connected_rpc(d.clone(), temp.path().join(socket)).await;
            let hello = rpc(
                &mut client,
                json!({"jsonrpc":"2.0", "id":0, "method":rpc_method::HELLO,
                    "params":{"client":"tui", "protocolVersion":PROTOCOL_VERSION, "agentId":caller}}),
            )
            .await;
            assert!(hello.error.is_none());
            let error = rpc(
                &mut client,
                json!({"jsonrpc":"2.0", "id":1, "method":rpc_method::AGENTS_PARK_IDLE,
                    "params":{"id":worker.id}}),
            )
            .await
            .error
            .unwrap();
            if caller.is_some() {
                assert_eq!(error.code, RpcError::REFUSED);
                assert_eq!(error.no_effect, Some(NoEffect::Refused));
                assert!(d.existing_handle(&worker.id).is_none());
            } else {
                assert_eq!(error.code, RpcError::NOT_ELIGIBLE);
                assert_eq!(error.no_effect, None);
                assert_eq!(error.no_effect(), Some(NoEffect::Refused));
            }
            drop(client);
            server.await.unwrap();
        }
        assert_eq!(
            d.reg.require_agent(&worker.id).unwrap().lifecycle,
            worker.lifecycle
        );
    }

    #[tokio::test]
    async fn disconnect_cancels_the_identity_wait_and_bridge_can_ack_the_exact_result() {
        use crate::daemon::test_support::{record, scratch_daemon, settle};
        use crate::delivery::tests::{attach_parent, durable_delivery_state, pump_once};
        use demi_protocol::agent::Lifecycle;
        use demi_protocol::delivery::{BridgeClaim, BridgeClaimKind, TurnStatus};
        use demi_protocol::ids::DeliveryId;
        use std::time::Duration;

        let (dir, d) = scratch_daemon();
        let mut parent = record("parent".into());
        parent.lifecycle = Lifecycle::Attached;
        d.reg.insert_agent(&parent).unwrap();
        attach_parent(&d, &parent);
        let mut child = record("child".into());
        child.parent_id = Some(parent.id.clone());
        child.spec.parent_id = child.parent_id.clone();
        d.reg.insert_agent(&child).unwrap();

        let (bridge_server, mut bridge) =
            connected_rpc(d.clone(), dir.path().join("bridge.sock")).await;
        let (wait_server, mut waiter) =
            connected_rpc(d.clone(), dir.path().join("waiter.sock")).await;
        for (client, kind) in [(&mut bridge, "bridge"), (&mut waiter, "mcp")] {
            let reply = rpc(
                client,
                json!({"jsonrpc":"2.0","id":1,"method":"hello","params":{
                    "client":kind,"protocolVersion":PROTOCOL_VERSION,"agentId":parent.id
                }}),
            )
            .await;
            assert!(reply.error.is_none(), "{reply:?}");
        }
        assert!(crate::delivery::listening_parent(&d, &parent.id).unwrap());
        let request =
            json!({"jsonrpc":"2.0","id":2,"method":"agents.wait","params":{"ids":[child.id]}});
        waiter
            .get_mut()
            .write_all(format!("{request}\n").as_bytes())
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(2), async {
            while !d.deliveries.waiting(&parent.id) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("identity-bound wait never registered");

        drop(waiter);
        tokio::time::timeout(Duration::from_secs(2), wait_server)
            .await
            .unwrap()
            .unwrap();
        // Joining the connection observes abort(), not yet the waiter task's
        // Drop. Observe the existing router guard, not a timer or a new RPC.
        tokio::time::timeout(Duration::from_secs(2), async {
            while d.deliveries.waiting(&parent.id) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("closed socket retained wait coverage");

        settle(
            &d.reg,
            &child,
            1,
            TurnStatus::Done,
            "result after disconnect",
        );
        let pending = d.reg.pending_deliveries().unwrap();
        let [row] = pending.as_slice() else {
            panic!("expected exactly one pending settlement")
        };
        assert_eq!(row.id, DeliveryId::from("child/1/1"));
        assert_eq!(row.parent_id.as_ref(), Some(&parent.id));
        assert_eq!(row.worker_id, child.id);
        assert_eq!(row.turn, 1);
        assert_eq!(durable_delivery_state(&d, &row.id), "pending");
        pump_once(&d);
        let notice: Value = read_rpc_line(&mut bridge).await;
        assert_eq!(notice["method"], notification::BRIDGE_CLAIM);
        let claim: BridgeClaim = serde_json::from_value(notice["params"].clone()).unwrap();
        assert_eq!(claim.kind, BridgeClaimKind::Deliveries);
        assert_eq!(
            claim.text,
            demi_protocol::envelope::format_results(&pending)
        );
        assert_eq!(
            durable_delivery_state(&d, &row.id),
            "pending",
            "a socket write isn't a bridge ack"
        );
        let reply = rpc(&mut bridge, json!({"jsonrpc":"2.0","id":3,"method":rpc_method::BRIDGE_ACK,"params":{"token":claim.token}})).await;
        assert!(reply.error.is_none(), "{reply:?}");
        tokio::time::timeout(Duration::from_secs(2), async {
            while durable_delivery_state(&d, &row.id) != "delivered" {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("bridge ack must commit the exact row as delivered");
        assert!(d.reg.pending_deliveries().unwrap().is_empty());
        drop(bridge);
        tokio::time::timeout(Duration::from_secs(2), bridge_server)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn reserved_panel_slash_never_gets_attributed_or_wakes_a_parked_target() {
        use crate::daemon::test_support::{record, scratch_daemon};
        let (dir, d) = scratch_daemon();
        let parent = record("parent".into());
        let mut child = record("child".into());
        child.parent_id = Some(parent.id.clone());
        d.panels.test_discovered(&child.id);
        assert!(d.panels.check_prompt(&parent.id, "/inventory").is_ok());
        assert!(d.panels.check_prompt(&child.id, "/ordinary").is_ok());
        d.reg.insert_agent(&parent).unwrap();
        d.reg.insert_agent(&child).unwrap();
        for (kind, identity) in [("cli", None), ("bridge", Some(&parent.id))] {
            let (server, mut client) =
                connected_rpc(d.clone(), dir.path().join(format!("{kind}.sock"))).await;
            let hello=rpc(&mut client,json!({"jsonrpc":"2.0","id":1,"method":"hello","params":{"client":kind,"protocolVersion":PROTOCOL_VERSION,"agentId":identity}})).await;
            assert!(hello.error.is_none());
            let reply=rpc(&mut client,json!({"jsonrpc":"2.0","id":2,"method":"agents.send","params":{"id":child.id,"text":"  /inventory reset","mode":"auto"}})).await;
            assert!(reply.error.unwrap().message.contains("owner-TUI only"));
            drop(client);
            server.await.unwrap();
        }
        assert!(d.existing_handle(&child.id).is_none());
        assert!(d.reg.launches(&child.id).unwrap().is_empty());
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

    fn settle_chat_reply(
        d: &Daemon,
        lead: &crate::registry::AgentRecord,
        text: &str,
        verified: bool,
    ) {
        let report = verified.then(|| {
            d.reg.insert_launch(&lead.id, 1).unwrap();
            demi_adapters::driver::ReportWitness {
                authority: d.reg.authority(&lead.id).unwrap().unwrap(),
                outcome: demi_protocol::agent::ReportOutcome::parse(text).0,
            }
        });
        d.reg
            .settle(
                lead,
                1,
                1,
                demi_protocol::ids::Timestamp(1),
                demi_adapters::driver::Settlement {
                    report,
                    source_message_id: Some("assistant-source".into()),
                    status: demi_protocol::delivery::TurnStatus::Done,
                    text: text.into(),
                    error: None,
                    usage: None,
                },
                None,
            )
            .unwrap();
    }

    #[tokio::test]
    async fn report_preflight_is_bound_to_the_current_headless_lead_connection() {
        use crate::daemon::test_support::{
            director_record, install_handle, record, scratch_daemon,
        };

        let (temp, d) = scratch_daemon();
        let root = director_record("root".into());
        let mut lead = record("lead".into());
        lead.parent_id = Some(root.id.clone());
        lead.lifecycle = Lifecycle::Running;
        d.reg.insert_agent(&root).unwrap();
        d.reg.insert_agent(&lead).unwrap();
        d.reg.insert_launch(&lead.id, 2).unwrap();
        let (h, _rx) = crate::agent::Handle::stub_live_writer();
        install_handle(&d, lead.id.clone(), h);
        let hello = |launch: Option<u32>| {
            json!({"jsonrpc":"2.0","id":1,"method":rpc_method::HELLO,
            "params":{"client":"bridge","agentId":lead.id,"protocolVersion":PROTOCOL_VERSION,"panelLaunch":launch}})
        };
        let check = |params: Value| json!({"jsonrpc":"2.0","id":2,"method":rpc_method::BRIDGE_REPORT_CHECK,"params":params});
        let request = check(json!({"launch":2}));
        let (old_server, mut old) = connected_rpc(d.clone(), temp.path().join("old.sock")).await;
        assert!(rpc(&mut old, hello(Some(2))).await.error.is_none());
        assert!(
            rpc(&mut old, check(json!({"launch":1})))
                .await
                .error
                .is_some()
        );
        assert!(
            rpc(&mut old, check(json!({"launch":2,"agentId":root.id})))
                .await
                .error
                .is_some()
        );
        let result = rpc(&mut old, request.clone()).await.result.unwrap();
        assert_eq!(result["authority"]["leadId"], lead.id.0);
        assert_eq!(result["eligible"], true);

        // An attached writer has no headless launch. It supersedes the old
        // registration but cannot ask for a correction on its behalf.
        let (new_server, mut new) = connected_rpc(d, temp.path().join("new.sock")).await;
        assert!(rpc(&mut new, hello(None)).await.error.is_none());
        assert!(rpc(&mut new, request.clone()).await.error.is_some());
        assert!(rpc(&mut old, request).await.error.is_some());
        drop((old, new));
        old_server.await.unwrap();
        new_server.await.unwrap();
    }

    #[tokio::test]
    async fn last_settled_turn_is_historical_and_owner_only_on_the_wire() {
        use crate::daemon::test_support::{director_record, record, scratch_daemon};
        use demi_protocol::agent::RunStatus;

        let (temp, d) = scratch_daemon();
        let root = director_record("root".into());
        let mut lead = record("lead".into());
        lead.parent_id = Some(root.id.clone());
        lead.spec.parent_id.clone_from(&lead.parent_id);
        d.reg.insert_agent(&root).unwrap();
        d.reg.insert_agent(&lead).unwrap();
        d.reg.set_lifecycle(&lead.id, &Lifecycle::Running).unwrap();
        settle_chat_reply(&d, &lead, "Outcome: blocked\nNeed an input", true);
        let handoff = d.reg.pending_handoffs().unwrap().pop().unwrap();
        assert!(d.reg.reveal_handoff(&handoff.target).unwrap());
        // A status label alone is neither a new live run nor a receipt.
        d.reg.set_status(&lead.id, RunStatus::Thinking).unwrap();

        for (kind, agent_id) in [("tui", None), ("bridge", Some(&root.id))] {
            let (server, mut client) =
                connected_rpc(d.clone(), temp.path().join(format!("turn-{kind}.sock"))).await;
            let mut hello = json!({"client":kind,"protocolVersion":PROTOCOL_VERSION});
            if let Some(id) = agent_id {
                hello["agentId"] = json!(id);
            }
            assert!(
                rpc(
                    &mut client,
                    json!({"jsonrpc":"2.0", "id":1, "method":rpc_method::HELLO, "params":hello}),
                )
                .await
                .error
                .is_none()
            );

            for (method, params) in [
                (rpc_method::AGENTS_LIST, json!({})),
                (rpc_method::AGENTS_GET, json!({"id":lead.id})),
                (rpc_method::AGENTS_RESOLVE, json!({"agent":lead.name})),
            ] {
                let result = rpc(
                    &mut client,
                    json!({"jsonrpc":"2.0", "id":2, "method":method, "params":params}),
                )
                .await
                .result
                .unwrap();
                let row = match method {
                    rpc_method::AGENTS_LIST => {
                        let rows = result.as_array().unwrap();
                        assert!(rows.iter().any(|r| {
                            r["id"] == json!(root.id) && r.get("lastSettledTurn").is_none()
                        }));
                        rows.iter().find(|r| r["id"] == json!(lead.id)).unwrap()
                    }
                    rpc_method::AGENTS_GET => &result["row"],
                    _ => &result,
                };
                assert_eq!(row["id"], json!(lead.id));
                assert_eq!(row["status"], json!("thinking"));
                if agent_id.is_none() {
                    assert_eq!(
                        row["lastSettledTurn"],
                        json!({"turn":1,"status":"done","reportOutcome":"blocked"})
                    );
                    assert_eq!(row["blockedHandoff"]["body"], "Need an input");
                    assert_eq!(row["blockedHandoff"]["target"], json!(handoff.target));
                } else {
                    assert!(row.get("lastSettledTurn").is_none());
                    assert!(row.get("blockedHandoff").is_none());
                }
            }
            if agent_id.is_some() {
                let sub = rpc(
                    &mut client,
                    json!({"jsonrpc":"2.0", "id":3, "method":rpc_method::EVENTS_SUBSCRIBE,
                    "params":{"ids":[lead.id]}}),
                )
                .await;
                assert!(sub.error.unwrap().message.contains("owner-only"));
            }
            drop(client);
            server.await.unwrap();
        }
    }

    #[tokio::test]
    async fn lead_reply_transport_exposes_only_non_consuming_owner_attention() {
        use crate::daemon::test_support::{director_record, record, scratch_daemon};
        use demi_protocol::agent::RunStatus;

        let (temp, d) = scratch_daemon();
        let root = director_record("root".into());
        let mut lead = record("lead".into());
        lead.parent_id = Some(root.id.clone());
        lead.spec.parent_id = lead.parent_id.clone();
        // The owner may see the first reply after the next turn starts.
        lead.lifecycle = Lifecycle::Running;
        lead.run_status = RunStatus::Thinking;
        for agent in [&root, &lead] {
            d.reg.insert_agent(agent).unwrap();
        }
        let raw = "Outcome: complete\ndisplay me";
        settle_chat_reply(&d, &lead, raw, true);
        let pending = d.reg.pending_deliveries().unwrap();

        for kind in ["cli", "tui", "bridge", "mcp"] {
            let (server, mut client) =
                connected_rpc(d.clone(), temp.path().join(format!("bound-{kind}.sock"))).await;
            let response = rpc(
                &mut client,
                json!({"jsonrpc":"2.0", "id":1, "method":rpc_method::HELLO,
                    "params":{"client":kind, "agentId":root.id, "protocolVersion":PROTOCOL_VERSION}}),
            )
            .await;
            assert!(response.error.is_none());
            let hello = response.result.unwrap();
            let caps = hello["capabilities"].as_array().unwrap();
            assert!(!caps.contains(&json!(chat::CAPABILITY)));
            assert!(!caps.contains(&json!(demi_protocol::topics::TOPICS_CAPABILITY)));
            assert!(!caps.contains(&json!(demi_protocol::topics::DIRECTOR_TOPICS_CAPABILITY)));
            for method in [
                rpc_method::CHAT_STATE,
                rpc_method::CHAT_STATE_V2,
                rpc_method::DIRECTOR_TOPICS,
                rpc_method::DIRECTOR_TOPIC_HISTORY,
                rpc_method::DIRECTOR_TOPIC_SEND,
                rpc_method::DIRECTOR_TOPIC_RENAME,
                rpc_method::DIRECTOR_TOPIC_LINK,
                rpc_method::CHAT_SET_PRESENTATION,
                rpc_method::CHAT_SET_BLOCK_SEEN,
                rpc_method::PROJECT_NEW_LEAD_REPLIES,
                rpc_method::PROJECT_SEE_LEAD_REPLIES,
                rpc_method::PROJECT_LEAD_REPLY_HISTORY,
                rpc_method::PROJECT_TOPICS,
                rpc_method::PROJECT_TOPIC_CREATE,
                rpc_method::PROJECT_TOPIC_HISTORY,
                rpc_method::PROJECT_TOPIC_SEND,
                rpc_method::PROJECT_UPDATE_CHECKPOINTS,
                rpc_method::PROJECT_REPORT,
                rpc_method::PROJECT_DISMISS_HANDOFF,
                rpc_method::PROJECT_REPLY_HANDOFF,
                rpc_method::PROJECT_ACK_UPDATES,
            ] {
                let response = rpc(
                    &mut client,
                    json!({"jsonrpc":"2.0", "id":2, "method":method, "params":null}),
                )
                .await;
                let error = response.error.unwrap();
                assert_eq!(error.code, RpcError::REFUSED);
                assert!(error.message.contains("owner-only"));
                assert_eq!(error.no_effect, Some(NoEffect::Refused));
            }
            drop(client);
            server.await.unwrap();
        }

        let (server, mut client) = connected_rpc(d.clone(), temp.path().join("owner.sock")).await;
        let hello = rpc(
            &mut client,
            json!({"jsonrpc":"2.0", "id":1, "method":rpc_method::HELLO,
                "params":{"client":"tui", "protocolVersion":PROTOCOL_VERSION}}),
        )
        .await
        .result
        .unwrap();
        assert!(
            hello["capabilities"]
                .as_array()
                .unwrap()
                .contains(&json!(project::CAPABILITY))
        );
        assert!(
            hello["capabilities"]
                .as_array()
                .unwrap()
                .contains(&json!(project::HISTORY_CAPABILITY))
        );
        assert!(
            hello["capabilities"]
                .as_array()
                .unwrap()
                .contains(&json!(chat::CAPABILITY))
        );
        assert!(
            hello["capabilities"]
                .as_array()
                .unwrap()
                .contains(&json!(demi_protocol::topics::TOPICS_CAPABILITY))
        );
        let scope = json!({"directorId":root.id,"leadId":lead.id});
        let topic = rpc(
            &mut client,
            json!({"jsonrpc":"2.0","id":10,"method":rpc_method::PROJECT_TOPIC_CREATE,
            "params":{"scope":scope,"title":"Release timing"}}),
        )
        .await
        .result
        .unwrap();
        let listed = rpc(
            &mut client,
            json!({"jsonrpc":"2.0","id":11,"method":rpc_method::PROJECT_TOPICS,
            "params":scope}),
        )
        .await
        .result
        .unwrap();
        assert_eq!(listed, json!([topic]));
        assert!(
            hello["capabilities"]
                .as_array()
                .unwrap()
                .contains(&json!(demi_protocol::topics::DIRECTOR_TOPICS_CAPABILITY))
        );
        let desk = rpc(
            &mut client,
            json!({"jsonrpc":"2.0","id":110,"method":rpc_method::DIRECTOR_TOPICS,
            "params":{"directorId":root.id}}),
        )
        .await
        .result
        .unwrap();
        assert!(desk["sessionGuard"].is_string());
        assert_eq!(
            desk["topics"],
            json!([{"directorId":root.id,"id":topic["id"],
            "title":"Release timing","origin":{"kind":"project","leadId":lead.id}}])
        );
        let updates = rpc(
            &mut client,
            json!({"jsonrpc":"2.0","id":12,"method":rpc_method::PROJECT_UPDATE_CHECKPOINTS,
            "params":{"directorId":root.id}}),
        )
        .await
        .result
        .unwrap();
        assert_eq!(updates[0]["latest"], json!(pending[0].id));
        let observed = json!([{"leadId":lead.id,"deliveryId":pending[0].id}]);
        assert!(
            hello["capabilities"]
                .as_array()
                .unwrap()
                .contains(&json!(project::REPORTS_CAPABILITY))
        );
        let excerpt = rpc(
            &mut client,
            json!({"jsonrpc":"2.0","id":120,"method":rpc_method::PROJECT_REPORT,
                "params":{"directorId":root.id,"observed":observed}}),
        )
        .await
        .result
        .unwrap();
        assert_eq!(excerpt["replies"][0]["result"]["text"], "display me");
        let ack = rpc(
            &mut client,
            json!({"jsonrpc":"2.0","id":13,"method":rpc_method::PROJECT_ACK_UPDATES,
            "params":{"directorId":root.id,"observed":observed}}),
        )
        .await
        .result
        .unwrap();
        assert_eq!(ack, observed);
        assert_eq!(d.reg.pending_deliveries().unwrap(), pending);
        assert_eq!(
            d.reg.new_lead_replies(&root.id).unwrap(),
            std::slice::from_ref(&lead.id)
        );
        let (watch_server, mut watcher) =
            connected_rpc(d.clone(), temp.path().join("watch.sock")).await;
        let hello = rpc(
            &mut watcher,
            json!({"jsonrpc":"2.0", "id":1, "method":rpc_method::HELLO,
                "params":{"client":"tui", "protocolVersion":PROTOCOL_VERSION}}),
        )
        .await;
        assert!(hello.error.is_none());
        let sub = rpc(
            &mut watcher,
            json!({"jsonrpc":"2.0", "id":2, "method":rpc_method::EVENTS_SUBSCRIBE,
                "params":{"ids":[lead.id]}}),
        )
        .await;
        assert!(sub.error.is_none());
        let expected = Notification::Row(d.owner_row(&lead).unwrap());

        for round in 0..3 {
            let seen = round == 2;
            let new = rpc(
                &mut watcher,
                json!({"jsonrpc":"2.0", "id":2, "method":rpc_method::PROJECT_NEW_LEAD_REPLIES,
                    "params":{"rootId":root.id}}),
            )
            .await
            .result
            .unwrap();
            assert_eq!(new, if seen { json!([]) } else { json!([lead.id]) });
            let state = rpc(
                &mut watcher,
                json!({"jsonrpc":"2.0", "id":3, "method":rpc_method::CHAT_STATE,
                "params":{"id":lead.id, "keys":[
                    {"kind":"settlement", "id":pending[0].id},
                    {"kind":"assistant", "id":"assistant-source"}
                ]}}),
            )
            .await
            .result
            .unwrap();
            let state: chat::ChatState = serde_json::from_value(state).unwrap();
            let lane = state.lead.unwrap();
            assert_eq!(lane.root_id, root.id);
            assert_eq!(lane.through_turn, 1);
            let [settlement, assistant] = state.blocks.as_slice() else {
                panic!("expected both exact keys, got {:?}", state.blocks);
            };
            assert_eq!(settlement.key.kind, chat::ChatBlockKind::Settlement);
            assert_eq!(settlement.key.id, pending[0].id.0);
            assert_eq!(assistant.key.kind, chat::ChatBlockKind::Assistant);
            assert_eq!(assistant.key.id, "assistant-source");
            for (block, passive_text) in [(settlement, None), (assistant, (!seen).then_some(raw))] {
                assert_eq!(block.seen, None);
                let link = block.link.as_ref().unwrap();
                assert_eq!(link.id, pending[0].id);
                assert_eq!(link.turn, 1);
                assert_eq!(link.passive_text.as_deref(), passive_text);
            }
            assert_eq!(lane.recent[0].seen, seen);
            // The independent writer acknowledges the reply only after the
            // second non-consuming read. A refused batch does not invalidate.
            if round == 1 {
                use tokio::sync::broadcast::error::TryRecvError;

                let mut nudges = d.bus.subscribe();
                let stale_lane = rpc(
                    &mut client,
                    json!({"jsonrpc":"2.0", "id":4, "method":rpc_method::PROJECT_SEE_LEAD_REPLIES,
                        "params":{"rootId":lead.id, "leadId":lead.id, "ids":[pending[0].id]}}),
                )
                .await
                .error
                .unwrap();
                assert_eq!(stale_lane.code, RpcError::REFUSED);
                assert_eq!(stale_lane.no_effect, Some(NoEffect::Refused));
                let bad = rpc(
                    &mut client,
                    json!({"jsonrpc":"2.0", "id":4, "method":rpc_method::PROJECT_SEE_LEAD_REPLIES,
                        "params":{"rootId":root.id, "leadId":lead.id, "ids":[pending[0].id, "foreign"]}}),
                )
                .await;
                let error = bad.error.unwrap();
                assert_eq!(error.code, RpcError::REFUSED);
                assert_eq!(error.no_effect, Some(NoEffect::Refused));
                assert_eq!(nudges.try_recv(), Err(TryRecvError::Empty));
                assert_eq!(
                    rpc(
                        &mut client,
                        json!({"jsonrpc":"2.0", "id":4, "method":rpc_method::PROJECT_NEW_LEAD_REPLIES,
                            "params":{"rootId":root.id}}),
                    )
                    .await
                    .result
                    .unwrap(),
                    json!([lead.id]),
                );
                for _ in 0..2 {
                    let response = rpc(
                        &mut client,
                        json!({"jsonrpc":"2.0", "id":4, "method":rpc_method::PROJECT_SEE_LEAD_REPLIES,
                            "params":{"rootId":root.id, "leadId":lead.id, "ids":[pending[0].id]}}),
                    )
                    .await;
                    assert_eq!(response.result.unwrap(), json!({}));
                }
                assert_eq!(nudges.try_recv().unwrap(), expected);
                assert_eq!(nudges.try_recv(), Err(TryRecvError::Empty));
                let received: Notification = read_rpc_line(&mut watcher).await;
                assert_eq!(received, expected);
                // The next iteration uses a fresh New query, not the row itself.
            }
        }
        drop(watcher);
        watch_server.await.unwrap();
        drop(client);
        server.await.unwrap();
        assert_eq!(d.reg.pending_deliveries().unwrap(), pending);
        assert!(d.existing_handle(&root.id).is_none());
        assert!(d.existing_handle(&lead.id).is_none());
    }

    #[tokio::test]
    async fn explicit_chat_receipts_emit_change_hints_and_update_lead_reply_history() {
        use crate::daemon::test_support::{director_record, record, scratch_daemon, settle};
        use demi_protocol::delivery::TurnStatus;
        use tokio::sync::broadcast::error::TryRecvError;

        let (temp, d) = scratch_daemon();
        let root = director_record("history-root".into());
        let mut lead = record("history-lead".into());
        lead.parent_id = Some(root.id.clone());
        lead.spec.parent_id = lead.parent_id.clone();
        d.reg.insert_agent(&root).unwrap();
        d.reg.insert_agent(&lead).unwrap();
        settle(&d.reg, &lead, 1, TurnStatus::Done, "history reply");
        let delivery_id = d.reg.pending_deliveries().unwrap()[0].id.clone();

        let (server, mut client) = connected_rpc(d.clone(), temp.path().join("history.sock")).await;
        let hello = rpc(
            &mut client,
            json!({"jsonrpc":"2.0", "id":1, "method":rpc_method::HELLO,
                "params":{"client":"tui", "protocolVersion":PROTOCOL_VERSION}}),
        )
        .await;
        assert!(hello.error.is_none());
        let expected_hint = Notification::Row(d.owner_row(&lead).unwrap());
        let mut hints = d.bus.subscribe();
        let read_history = |id| {
            json!({
                "jsonrpc":"2.0", "id":id, "method":rpc_method::PROJECT_LEAD_REPLY_HISTORY,
                "params":{"rootId":root.id, "leadId":lead.id}
            })
        };
        let history = rpc(&mut client, read_history(2)).await.result.unwrap();
        let history: project::LeadReplyHistoryPage = serde_json::from_value(history).unwrap();
        assert_eq!(history.replies.len(), 1);
        assert_eq!(history.replies[0].reply.id, delivery_id);
        assert_eq!(history.replies[0].reply.result.text, "history reply");
        assert!(!history.replies[0].seen);

        let key = json!({"kind":"settlement", "id":delivery_id});
        let set_seen = |id, agent, seen| {
            json!({
                "jsonrpc":"2.0", "id":id, "method":rpc_method::CHAT_SET_BLOCK_SEEN,
                "params":{"id":agent, "key":key, "leadReceipt":delivery_id, "seen":seen}
            })
        };
        for (id, seen) in [(3, true), (7, false)] {
            let response = rpc(&mut client, set_seen(id, &lead.id, seen)).await;
            assert_eq!(response.result.unwrap(), json!({}));
            assert_eq!(hints.try_recv().unwrap(), expected_hint);
            let history = rpc(&mut client, read_history(id + 1)).await.result.unwrap();
            assert_eq!(history["replies"][0]["seen"], json!(seen));
            let state = rpc(
                &mut client,
                json!({"jsonrpc":"2.0", "id":id + 2, "method":rpc_method::CHAT_STATE,
                    "params":{"id":lead.id, "keys":[key]}}),
            )
            .await
            .result
            .unwrap();
            assert_eq!(
                state["blocks"],
                json!([{
                    "key":key, "seen":seen, "link":{"id":delivery_id, "turn":1}
                }])
            );
            let retry = rpc(&mut client, set_seen(id + 3, &lead.id, seen)).await;
            assert_eq!(retry.result.unwrap(), json!({}));
            assert_eq!(hints.try_recv(), Err(TryRecvError::Empty));
        }

        // A valid receipt cannot be used to mutate a chat outside its lane.
        let unavailable = rpc(&mut client, set_seen(11, &root.id, true)).await;
        let error = unavailable.error.unwrap();
        assert_eq!(error.code, RpcError::REFUSED);
        assert_eq!(error.no_effect, Some(NoEffect::Refused));
        assert_eq!(hints.try_recv(), Err(TryRecvError::Empty));
        let history = rpc(&mut client, read_history(12)).await.result.unwrap();
        assert_eq!(history["replies"][0]["seen"], json!(false));

        drop(client);
        server.await.unwrap();
        assert!(d.existing_handle(&root.id).is_none());
        assert!(d.existing_handle(&lead.id).is_none());
    }

    #[tokio::test]
    async fn owner_write_validation_has_evidence_but_a_failed_sql_commit_does_not() {
        use crate::daemon::test_support::{record, scratch_daemon};
        use demi_protocol::project::MAX_LEAD_REPLY_BATCH;
        use tokio::sync::broadcast::error::TryRecvError;

        let (temp, d) = scratch_daemon();
        let chat = record("chat".into());
        d.reg.insert_agent(&chat).unwrap();
        let (server, mut client) = connected_rpc(d.clone(), temp.path().join("write.sock")).await;
        let hello = rpc(
            &mut client,
            json!({"jsonrpc":"2.0", "id":0, "method":rpc_method::HELLO,
                "params":{"client":"tui", "protocolVersion":PROTOCOL_VERSION}}),
        )
        .await;
        assert!(hello.error.is_none());
        let mut hints = d.bus.subscribe();
        for (method, params, message) in [
            (
                rpc_method::CHAT_SET_BLOCK_SEEN,
                json!({"id":"missing", "key":{"kind":"assistant", "id":" "}, "seen":true}),
                "chat block ID must not be blank".into(),
            ),
            (
                rpc_method::PROJECT_SEE_LEAD_REPLIES,
                json!({"rootId":"missing", "leadId":"missing", "ids":vec!["id"; MAX_LEAD_REPLY_BATCH + 1]}),
                format!("at most {MAX_LEAD_REPLY_BATCH} lead reply IDs may be marked at once"),
            ),
            (
                rpc_method::CHAT_SET_PRESENTATION,
                json!({"id":"missing", "allActivity":true}),
                "unknown agent missing".into(),
            ),
        ] {
            let error = rpc(
                &mut client,
                json!({"jsonrpc":"2.0", "id":1, "method":method, "params":params}),
            )
            .await
            .error
            .unwrap();
            assert_eq!(error.code, RpcError::REFUSED);
            assert_eq!(error.message, message);
            assert_eq!(error.no_effect, Some(NoEffect::Refused));
        }

        // The write itself succeeds, but the deferred constraint fails at commit.
        rusqlite::Connection::open(d.cfg.paths.db())
            .unwrap()
            .execute_batch(
                "CREATE TABLE test_parent(id INTEGER PRIMARY KEY);
                 CREATE TABLE test_child(id INTEGER REFERENCES test_parent(id) DEFERRABLE INITIALLY DEFERRED);
                 CREATE TRIGGER fail_commit AFTER INSERT ON chat_presentations
                 BEGIN INSERT INTO test_child VALUES (1); END;",
            )
            .unwrap();
        let error = rpc(
            &mut client,
            json!({"jsonrpc":"2.0", "id":2, "method":rpc_method::CHAT_SET_PRESENTATION,
                "params":{"id":chat.id, "allActivity":true}}),
        )
        .await
        .error
        .unwrap();
        assert_eq!(error.code, RpcError::REFUSED);
        assert!(error.message.contains("FOREIGN KEY constraint failed"));
        assert_eq!(error.no_effect(), None);
        assert_eq!(hints.try_recv(), Err(TryRecvError::Empty));
        let state = rpc(
            &mut client,
            json!({"jsonrpc":"2.0", "id":3, "method":rpc_method::CHAT_STATE,
                "params":{"id":chat.id}}),
        )
        .await
        .result
        .unwrap();
        assert_eq!(state["allActivity"], false);
        drop(client);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn quiet_chat_rpc_notifies_only_actual_changes_and_guards_automatic_receipts() {
        use crate::daemon::test_support::{director_record, record, scratch_daemon};
        use tokio::sync::broadcast::error::TryRecvError;

        let (temp, d) = scratch_daemon();
        let root = director_record("chat-root".into());
        let mut lead = record("chat-lead".into());
        lead.parent_id = Some(root.id.clone());
        lead.spec.parent_id = lead.parent_id.clone();
        d.reg.insert_agent(&root).unwrap();
        d.reg.insert_agent(&lead).unwrap();
        settle_chat_reply(&d, &lead, "chat result", false);
        let delivery = d.reg.pending_deliveries().unwrap()[0].id.clone();

        let (server, mut client) = connected_rpc(d.clone(), temp.path().join("chat.sock")).await;
        let hello = rpc(
            &mut client,
            json!({"jsonrpc":"2.0", "id":1, "method":rpc_method::HELLO,
                "params":{"client":"tui", "protocolVersion":PROTOCOL_VERSION}}),
        )
        .await
        .result
        .unwrap();
        assert!(
            hello["capabilities"]
                .as_array()
                .unwrap()
                .contains(&json!(chat::CAPABILITY))
        );
        let expected = Notification::Row(d.owner_row(&lead).unwrap());
        let mut hints = d.bus.subscribe();
        let set_presentation = |id, all| {
            json!({"jsonrpc":"2.0", "id":id, "method":rpc_method::CHAT_SET_PRESENTATION,
                "params":{"id":lead.id, "allActivity":all}})
        };
        assert_eq!(
            rpc(&mut client, set_presentation(2, true))
                .await
                .result
                .unwrap(),
            json!({})
        );
        assert_eq!(hints.try_recv().unwrap(), expected);
        assert_eq!(
            rpc(&mut client, set_presentation(3, true))
                .await
                .result
                .unwrap(),
            json!({})
        );
        assert_eq!(hints.try_recv(), Err(TryRecvError::Empty));

        let set_seen = |id, seen| {
            json!({"jsonrpc":"2.0", "id":id, "method":rpc_method::CHAT_SET_BLOCK_SEEN,
                "params":{"id":lead.id, "key":{"kind":"settlement", "id":delivery.0},
                    "seen":seen, "leadReceipt":delivery.0}})
        };
        assert_eq!(
            rpc(&mut client, set_seen(4, true)).await.result.unwrap(),
            json!({})
        );
        assert_eq!(hints.try_recv().unwrap(), expected);
        assert_eq!(
            rpc(&mut client, set_seen(5, true)).await.result.unwrap(),
            json!({})
        );
        assert_eq!(hints.try_recv(), Err(TryRecvError::Empty));
        assert_eq!(
            rpc(&mut client, set_seen(6, false)).await.result.unwrap(),
            json!({})
        );
        assert_eq!(hints.try_recv().unwrap(), expected);

        let automatic = rpc(
            &mut client,
            json!({"jsonrpc":"2.0", "id":7, "method":rpc_method::PROJECT_SEE_LEAD_REPLIES,
                "params":{"rootId":root.id, "leadId":lead.id, "ids":[delivery.0]}}),
        )
        .await;
        assert_eq!(automatic.result.unwrap(), json!({}));
        assert_eq!(hints.try_recv(), Err(TryRecvError::Empty));
        let state = rpc(
            &mut client,
            json!({"jsonrpc":"2.0", "id":8, "method":rpc_method::CHAT_STATE,
                "params":{"id":lead.id, "keys":[{"kind":"settlement", "id":delivery.0}]}}),
        )
        .await
        .result
        .unwrap();
        assert_eq!(state["allActivity"], json!(true));
        assert_eq!(
            state["blocks"],
            json!([{
                "key":{"kind":"settlement", "id":delivery.0},
                "seen":false,
                "link":{"id":delivery.0, "turn":1}
            }])
        );
        assert_eq!(state["lead"]["recent"][0]["seen"], json!(false));
        assert_eq!(d.reg.pending_deliveries().unwrap().len(), 1);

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
            wake_on_steer: false,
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
                d.reg.set_workspace_created(&id, false).unwrap();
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
                    agent_id: "scout".into(),
                },
                RpcError::ATTACH_SESSION_LOCKED,
                "a harness still holds the agent's session lock; if Pi is attached, quit it from `demi repair attach --id scout`, otherwise the handoff is still finishing: retry in a moment",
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
