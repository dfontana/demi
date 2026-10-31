//! Result arbitration. Reservations are memory-only: loss of a connection or
//! daemon releases them, never a persisted in-flight state that can strand work.
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use demi_protocol::attach::LeaseState;
use demi_protocol::delivery::{Delivery, MAX_WAIT_MS, WaitParams};
use demi_protocol::ids::{AgentId, DeliveryId};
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
    bridges: HashMap<AgentId, (u64, mpsc::UnboundedSender<BridgeBatch>)>,
}
struct Scope {
    caller: Option<AgentId>,
    ids: Option<Vec<AgentId>>,
}
pub struct BridgeBatch {
    pub deliveries: Vec<Delivery>,
    pub accepted: oneshot::Sender<()>,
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
        let lease = d.reg.lease(&parent)?.filter(|l| l.active());
        let bridge = if let Some(l) = lease {
            if l.status.state != LeaseState::Attached {
                continue;
            }
            let Some((_, tx)) = s.bridges.get(&parent) else {
                continue;
            };
            Some(tx.clone())
        } else {
            None
        };
        // Do not auto-resume interrupted, failed or rate-limited work. Parked
        // idle parents can be relaunched by this new delivery, just like send.
        let Some(a) = d.reg.agent(&parent)? else {
            continue;
        };
        if bridge.is_none()
            && !matches!(
                a.lifecycle,
                demi_protocol::agent::Lifecycle::Running | demi_protocol::agent::Lifecycle::Parked
            )
        {
            continue;
        }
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
                tx.send(BridgeBatch {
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
    Ok(())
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
