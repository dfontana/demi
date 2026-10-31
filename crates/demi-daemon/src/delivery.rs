//! Result arbitration. Reservations are memory-only: loss of a connection or
//! daemon releases them, never a persisted in-flight state that can strand work.
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use demi_protocol::attach::LeaseState;
use demi_protocol::delivery::{Delivery, MAX_WAIT_MS, WaitParams};
use demi_protocol::ids::{AgentId, DeliveryId, RequestId};
use demi_protocol::interaction::RoutedRequest;
use tokio::sync::{mpsc, oneshot};

use crate::agent::Cmd;
use crate::daemon::Daemon;
use crate::util::Result;

#[derive(Default)]
pub struct Router {
    state: Mutex<State>,
}
#[derive(Default)]
struct State {
    next: u64,
    waits: HashMap<u64, Scope>,
    reserved: HashSet<DeliveryId>,
    reserved_requests: HashSet<RequestId>,
    bridges: HashMap<AgentId, (u64, mpsc::UnboundedSender<BridgeBatch>)>,
}
struct Scope {
    caller: Option<AgentId>,
    ids: Option<Vec<AgentId>>,
}
pub enum BridgeBatch {
    Deliveries {
        deliveries: Vec<Delivery>,
        accepted: oneshot::Sender<()>,
    },
    Requests {
        requests: Vec<RoutedRequest>,
        accepted: oneshot::Sender<()>,
    },
}

/// Kept through the socket write (wait), or the harness receipt (push).
/// Dropping it on cancellation makes these rows eligible again.
pub struct Claim {
    d: Arc<Daemon>,
    pub deliveries: Vec<Delivery>,
}
impl Claim {
    pub fn commit(&self, state: &str) -> Result<()> {
        self.d.reg.delivery_state(&self.ids(), state)
    }
    fn ids(&self) -> Vec<DeliveryId> {
        self.deliveries.iter().map(|v| v.id.clone()).collect()
    }
}
impl Drop for Claim {
    fn drop(&mut self) {
        let mut s = self.d.deliveries.state.lock().unwrap();
        for id in self.ids() {
            s.reserved.remove(&id);
        }
    }
}

struct RequestClaim {
    d: Arc<Daemon>,
    requests: Vec<RoutedRequest>,
}
impl RequestClaim {
    fn ids(&self) -> Vec<RequestId> {
        self.requests.iter().map(|r| r.request.id.clone()).collect()
    }
    fn commit(&self) -> Result<()> {
        self.d.reg.mark_request_routes_delivered(&self.ids())
    }
}
impl Drop for RequestClaim {
    fn drop(&mut self) {
        let mut s = self.d.deliveries.state.lock().unwrap();
        for id in self.ids() {
            s.reserved_requests.remove(&id);
        }
    }
}
struct WaitRegistration {
    d: Arc<Daemon>,
    id: u64,
}
impl Drop for WaitRegistration {
    fn drop(&mut self) {
        self.d
            .deliveries
            .state
            .lock()
            .unwrap()
            .waits
            .remove(&self.id);
    }
}
pub struct BridgeRegistration {
    d: Arc<Daemon>,
    agent: AgentId,
    id: u64,
}
impl Drop for BridgeRegistration {
    fn drop(&mut self) {
        let mut s = self.d.deliveries.state.lock().unwrap();
        if s.bridges
            .get(&self.agent)
            .is_some_and(|(id, _)| *id == self.id)
        {
            s.bridges.remove(&self.agent);
        }
    }
}

fn covers(d: &Daemon, scope: &Scope, worker: &AgentId) -> Result<bool> {
    if let Some(ids) = &scope.ids {
        return Ok(ids.contains(worker));
    }
    // Identity-bound waits cover descendants, not unrelated agents. A human
    // defaults to the whole tree. Resolve from current rows, including children
    // dispatched after the wait began.
    let Some(caller) = &scope.caller else {
        return Ok(true);
    };
    let mut current = d.reg.agent(worker)?.and_then(|a| a.parent_id);
    let mut seen = HashSet::new();
    while let Some(id) = current {
        if &id == caller {
            return Ok(true);
        }
        if !seen.insert(id.clone()) {
            break;
        }
        current = d.reg.agent(&id)?.and_then(|a| a.parent_id);
    }
    Ok(false)
}

pub async fn wait(d: Arc<Daemon>, caller: Option<AgentId>, p: WaitParams) -> Result<Claim> {
    let ms = p.timeout_ms.unwrap_or(MAX_WAIT_MS);
    if ms > MAX_WAIT_MS {
        return Err("timeoutMs must be at most 120000".into());
    }
    if let Some(ids) = &p.ids {
        for id in ids {
            if d.reg.agent(id)?.is_none() {
                return Err(format!("unknown agent {id}"));
            }
        }
    }
    let registration = {
        let mut s = d.deliveries.state.lock().unwrap();
        s.next += 1;
        let id = s.next;
        s.waits.insert(id, Scope { caller, ids: p.ids });
        WaitRegistration { d: d.clone(), id }
    };
    let deadline = tokio::time::Instant::now() + Duration::from_millis(ms);
    loop {
        {
            let mut s = d.deliveries.state.lock().unwrap();
            let mut deliveries = Vec::new();
            for v in d.reg.pending_deliveries()? {
                if !s.reserved.contains(&v.id)
                    && covers(&d, &s.waits[&registration.id], &v.worker_id)?
                {
                    deliveries.push(v);
                }
            }
            if !deliveries.is_empty() {
                s.reserved.extend(deliveries.iter().map(|v| v.id.clone()));
                return Ok(Claim {
                    d: d.clone(),
                    deliveries,
                });
            }
        }
        if tokio::time::Instant::now() >= deadline {
            return Ok(Claim {
                d,
                deliveries: vec![],
            });
        }
        tokio::time::sleep_until(
            deadline.min(tokio::time::Instant::now() + Duration::from_millis(20)),
        )
        .await;
    }
}

pub fn bridge(
    d: Arc<Daemon>,
    agent: AgentId,
) -> (BridgeRegistration, mpsc::UnboundedReceiver<BridgeBatch>) {
    let (tx, rx) = mpsc::unbounded_channel();
    let mut s = d.deliveries.state.lock().unwrap();
    s.next += 1;
    let id = s.next;
    s.bridges.insert(agent.clone(), (id, tx));
    (
        BridgeRegistration {
            d: d.clone(),
            agent,
            id,
        },
        rx,
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Recipient {
    Headless,
    Bridge,
}

/// Shared by result/request routing and completion notifications. Merely
/// having a director row is not a listener: a stopping/dead writer or an
/// attach handoff without a live bridge cannot receive a push.
fn recipient(d: &Daemon, parent: &AgentId, bridge_live: bool) -> Result<Option<Recipient>> {
    let Some(record) = d.reg.agent(parent)? else {
        return Ok(None);
    };
    let lease = d.reg.lease(parent)?.filter(|lease| lease.active());
    if record.stop_intent.is_some() {
        return Ok(None);
    }
    if let Some(lease) = lease {
        return Ok((lease.status.state == LeaseState::Attached && bridge_live)
            .then_some(Recipient::Bridge));
    }
    if let Some(workspace) = &record.workspace_id
        && d.reg
            .workspace(workspace)?
            .is_none_or(|workspace| workspace.state != "active")
    {
        return Ok(None);
    }
    Ok(match record.lifecycle {
        demi_protocol::agent::Lifecycle::Running if d.rpc_live(parent)? => {
            Some(Recipient::Headless)
        }
        demi_protocol::agent::Lifecycle::Parked { .. } => Some(Recipient::Headless),
        _ => None,
    })
}

pub(crate) fn listening_parent(d: &Daemon, parent: &AgentId) -> Result<bool> {
    let state = d.deliveries.state.lock().unwrap();
    let bridge_live = state
        .bridges
        .get(parent)
        .is_some_and(|(_, tx)| !tx.is_closed());
    recipient(d, parent, bridge_live).map(|recipient| recipient.is_some())
}

pub fn start(d: Arc<Daemon>) {
    tokio::spawn(async move {
        loop {
            if let Err(e) = pump(&d) {
                eprintln!("demid: deliveries: {e}");
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    });
}
fn pump(d: &Arc<Daemon>) -> Result<()> {
    let mut s = d.deliveries.state.lock().unwrap();
    let mut groups: HashMap<AgentId, Vec<Delivery>> = HashMap::new();
    for v in d.reg.pending_deliveries()? {
        let Some(parent) = &v.parent_id else { continue };
        if s.reserved.contains(&v.id) {
            continue;
        }
        let mut waiting = false;
        for scope in s.waits.values() {
            if covers(d, scope, &v.worker_id)? {
                waiting = true;
                break;
            }
        }
        if !waiting {
            groups.entry(parent.clone()).or_default().push(v);
        }
    }
    for (parent, deliveries) in groups {
        let bridge = s.bridges.get(&parent).filter(|(_, tx)| !tx.is_closed());
        let Some(target) = recipient(d, &parent, bridge.is_some())? else {
            continue;
        };
        let bridge = (target == Recipient::Bridge).then(|| bridge.unwrap().1.clone());
        for v in &deliveries {
            s.reserved.insert(v.id.clone());
        }
        let claim = Claim {
            d: d.clone(),
            deliveries,
        };
        let d = d.clone();
        tokio::spawn(async move {
            let accepted = if let Some(tx) = bridge {
                let (accepted, rx) = oneshot::channel();
                tx.send(BridgeBatch::Deliveries {
                    deliveries: claim.deliveries.clone(),
                    accepted,
                })
                .is_ok()
                    && rx.await.is_ok()
            } else {
                let (reply, rx) = oneshot::channel();
                match d.handle(&parent) {
                    Ok(h)
                        if h.tx
                            .send(Cmd::Deliver {
                                text: format_results(&claim.deliveries),
                                reply,
                            })
                            .is_ok() =>
                    {
                        matches!(rx.await, Ok(Ok(())))
                    }
                    _ => false,
                }
            };
            if accepted && let Err(e) = claim.commit("delivered") {
                eprintln!("demid: deliveries: {e}");
            }
            // Failed/refused writes release pending rows; next pump retries.
        });
    }

    let mut request_groups: HashMap<AgentId, Vec<RoutedRequest>> = HashMap::new();
    for (parent, request) in d.reg.pending_request_routes()? {
        if !s.reserved_requests.contains(&request.request.id) {
            request_groups.entry(parent).or_default().push(request);
        }
    }
    for (parent, requests) in request_groups {
        let bridge = s.bridges.get(&parent).filter(|(_, tx)| !tx.is_closed());
        let Some(target) = recipient(d, &parent, bridge.is_some())? else {
            continue;
        };
        let bridge = (target == Recipient::Bridge).then(|| bridge.unwrap().1.clone());
        s.reserved_requests
            .extend(requests.iter().map(|r| r.request.id.clone()));
        let claim = RequestClaim {
            d: d.clone(),
            requests,
        };
        let d = d.clone();
        tokio::spawn(async move {
            let accepted = if let Some(tx) = bridge {
                let (accepted, rx) = oneshot::channel();
                tx.send(BridgeBatch::Requests {
                    requests: claim.requests.clone(),
                    accepted,
                })
                .is_ok()
                    && rx.await.is_ok()
            } else {
                let (reply, rx) = oneshot::channel();
                match d.handle(&parent) {
                    Ok(h)
                        if h.tx
                            .send(Cmd::Deliver {
                                text: format_requests(&claim.requests),
                                reply,
                            })
                            .is_ok() =>
                    {
                        matches!(rx.await, Ok(Ok(())))
                    }
                    _ => false,
                }
            };
            if accepted && let Err(e) = claim.commit() {
                eprintln!("demid: request routes: {e}");
            }
        });
    }
    Ok(())
}

pub fn format_requests(requests: &[RoutedRequest]) -> String {
    requests
        .iter()
        .map(|r| {
            let body = serde_json::to_string_pretty(&r.request.body)
                .unwrap_or_else(|e| format!("request body unavailable: {e}"));
            format!(
                "<agent-request id=\"{}\" agent=\"{}\">\n{}\n</agent-request>",
                escape(&r.request.id.0),
                escape(&r.agent_name),
                escape(&body)
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn format_results(deliveries: &[Delivery]) -> String {
    deliveries.iter().map(|v| {
        let status = serde_json::to_value(v.status).unwrap();
        format!("<agent-result id=\"{}\" name=\"{}\" turn=\"{}\" status=\"{}\">\n{}\n</agent-result>",
            escape(&v.worker_id.0), escape(&v.worker_name), v.turn, status.as_str().unwrap(), v.text)
    }).collect::<Vec<_>>().join("\n")
}
fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}
