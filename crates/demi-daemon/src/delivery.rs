//! Result arbitration. Reservations are memory-only: loss of a connection or
//! daemon releases them, never a persisted in-flight state that can strand work.
//! The same live bridge registration routes read-only session scope queries.
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use demi_protocol::attach::LeaseState;
use demi_protocol::control::ScopedModels;
use demi_protocol::delivery::{
    BridgeClaim, BridgeClaimKind, Delivery, MAX_WAIT_MS, TurnStatus, WaitParams,
};
use demi_protocol::envelope;
use demi_protocol::ids::{AgentId, DeliveryId, RequestId};
use demi_protocol::interaction::RoutedRequest;
use demi_protocol::meta::ProjectResultProvenance;
use tokio::sync::{mpsc, oneshot};

use crate::agent::Cmd;
use crate::daemon::Daemon;
use crate::registry::DeliveryState;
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
    bridges: HashMap<AgentId, BridgeChannels>,
    /// Refused pushes (e.g. Pi refusing a prompt while compacting) retry
    /// after an exponential delay per parent instead of every pump tick.
    backoff: HashMap<AgentId, (tokio::time::Instant, Duration)>,
}
const BACKOFF_FIRST: Duration = Duration::from_millis(200);
const BACKOFF_MAX: Duration = Duration::from_secs(2);
const WAIT_POLL_INTERVAL: Duration = Duration::from_millis(20);
const DELIVERY_PUMP_TICK_INTERVAL: Duration = Duration::from_millis(100);

impl State {
    fn backing_off(&self, parent: &AgentId) -> bool {
        self.backoff
            .get(parent)
            .is_some_and(|(until, _)| tokio::time::Instant::now() < *until)
    }
}

/// Record a push outcome for `parent`'s retry delay.
fn pushed(d: &Daemon, parent: &AgentId, accepted: bool) {
    let mut s = d.deliveries.state.lock().unwrap();
    if accepted {
        s.backoff.remove(parent);
        return;
    }
    let delay = s
        .backoff
        .get(parent)
        .map_or(BACKOFF_FIRST, |(_, delay)| (*delay * 2).min(BACKOFF_MAX));
    s.backoff
        .insert(parent.clone(), (tokio::time::Instant::now() + delay, delay));
}
impl Router {
    /// `agent` is blocked in a native `wait` (capacity: §11 Limits).
    pub(crate) fn waiting(&self, agent: &AgentId) -> bool {
        let s = self.state.lock().unwrap();
        s.waits.values().any(|w| w.caller.as_ref() == Some(agent))
    }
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

impl BridgeBatch {
    /// Render the typed reservation before sending it across the bridge wire.
    pub(crate) fn claim(&self, token: String) -> BridgeClaim {
        let (kind, text) = match self {
            Self::Deliveries { deliveries, .. } => (
                BridgeClaimKind::Deliveries,
                envelope::format_results(deliveries),
            ),
            Self::Requests { requests, .. } => (
                BridgeClaimKind::Requests,
                envelope::format_requests(requests),
            ),
        };
        BridgeClaim { kind, token, text }
    }

    /// Signal acceptance. A dropped waiter does not undo the bridge's
    /// successfully received ack.
    fn accepted(self) {
        let (Self::Deliveries { accepted, .. } | Self::Requests { accepted, .. }) = self;
        let _ = accepted.send(());
    }
}

/// Accept one token held by this connection. Removal is the commit point; an
/// absent, stale, duplicate or foreign token leaves every reservation alone.
pub(crate) fn acknowledge_bridge_batch(
    batches: &mut HashMap<String, BridgeBatch>,
    token: &str,
) -> bool {
    let Some(batch) = batches.remove(token) else {
        return false;
    };
    batch.accepted();
    true
}

/// Kept through the socket write (wait), or the harness receipt (push).
/// Dropping it on cancellation makes these rows eligible again.
pub struct Claim {
    d: Arc<Daemon>,
    pub deliveries: Vec<Delivery>,
    /// The wait ended because the owner's message is queued for the caller.
    pub owner_message: bool,
}
impl Claim {
    pub fn commit(&self, state: DeliveryState) -> Result<()> {
        self.d.reg.delivery_state(&self.ids(), state)
    }
    fn ids(&self) -> Vec<DeliveryId> {
        self.deliveries.iter().map(|v| v.id.clone()).collect()
    }

    /// Classify an existing reservation, outside the router lock. This is
    /// display evidence, never a gate or an additional delivery transition.
    pub(crate) fn project_result(&self, parent: &AgentId) -> Option<ProjectResultProvenance> {
        if self.owner_message {
            return None;
        }
        let lead = &self.deliveries.first()?.worker_id;
        let direct_lane = self.deliveries.iter().all(|row| {
            row.parent_id.as_ref() == Some(parent)
                && &row.worker_id == lead
                && row.status == TurnStatus::Done
                && row.error.is_none()
        });
        if direct_lane
            // Preserve existing direct-lead batch classification exactly.
            // Settle-time proof rejects pending legacy and reparented rows.
            && self
                .d
                .reg
                .all_in_live_lead_lane(parent, lead, &self.ids())
                .unwrap_or(false)
        {
            return Some(ProjectResultProvenance {
                root_id: parent.clone(),
                lead_id: lead.clone(),
            });
        }

        // Nested attribution is deliberately narrower than direct-lead
        // attribution: one successful child settlement, with a canonical
        // source and the exact frozen live parent/child edge. Mixed batches,
        // legacy rows, and retargeted deliveries remain unlabelled.
        if self.deliveries.len() != 1 {
            return None;
        }
        let child = &self.deliveries[0];
        (child.parent_id.as_ref() == Some(parent)
            && child.status == TurnStatus::Done
            && child.error.is_none()
            && self
                .d
                .reg
                .exact_live_child_result(parent, &child.worker_id, &child.id)
                .unwrap_or(false))
        .then(|| ProjectResultProvenance {
            // The existing typed names represent this immediate edge on the
            // child session: root_id is its parent, lead_id is the child.
            root_id: parent.clone(),
            lead_id: child.worker_id.clone(),
        })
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
pub(crate) type ScopeQuery = oneshot::Sender<Option<ScopedModels>>;
pub(crate) const MAX_SCOPE_QUERIES: usize = 8;

struct BridgeChannels {
    id: u64,
    pushes: mpsc::UnboundedSender<BridgeBatch>,
    model_queries: mpsc::Sender<ScopeQuery>,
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
            .is_some_and(|bridge| bridge.id == self.id)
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
    let parent = d.reg.agent(worker)?.and_then(|a| a.parent_id);
    d.reg.has_ancestor(parent, caller)
}

pub async fn wait(d: Arc<Daemon>, caller: Option<AgentId>, p: WaitParams) -> Result<Claim> {
    let p_caller = caller.clone();
    let ms = p.timeout_ms.unwrap_or(MAX_WAIT_MS);
    if ms > MAX_WAIT_MS {
        return Err(format!("timeoutMs must be at most {MAX_WAIT_MS}"));
    }
    if let Some(ids) = &p.ids {
        for id in ids {
            d.reg.require_agent(id)?;
        }
    }
    let registration = {
        let mut s = d.deliveries.state.lock().unwrap();
        s.next += 1;
        let id = s.next;
        s.waits.insert(
            id,
            Scope {
                caller: caller.clone(),
                ids: p.ids,
            },
        );
        WaitRegistration { d: d.clone(), id }
    };
    let deadline = tokio::time::Instant::now() + Duration::from_millis(ms);
    // The owner's steering message waits in the caller's queue until this
    // tool call returns; holding it for the whole timeout made the owner
    // retype. Such a wait returns at once, with whatever has settled.
    let owner_waiting = |d: &Daemon| {
        p_caller
            .as_ref()
            .is_some_and(|caller| d.reg.owner_steer_queued(caller))
    };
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
            let owner_message = owner_waiting(&d);
            if !deliveries.is_empty() || owner_message {
                s.reserved.extend(deliveries.iter().map(|v| v.id.clone()));
                return Ok(Claim {
                    d: d.clone(),
                    deliveries,
                    owner_message,
                });
            }
        }
        if tokio::time::Instant::now() >= deadline {
            return Ok(Claim {
                d,
                deliveries: vec![],
                owner_message: false,
            });
        }
        tokio::time::sleep_until(deadline.min(tokio::time::Instant::now() + WAIT_POLL_INTERVAL))
            .await;
    }
}

pub fn bridge(
    d: Arc<Daemon>,
    agent: AgentId,
) -> (
    BridgeRegistration,
    mpsc::UnboundedReceiver<BridgeBatch>,
    mpsc::Receiver<ScopeQuery>,
) {
    let (tx, rx) = mpsc::unbounded_channel();
    let (model_queries, model_rx) = mpsc::channel(MAX_SCOPE_QUERIES);
    let mut s = d.deliveries.state.lock().unwrap();
    s.next += 1;
    let id = s.next;
    s.bridges.insert(
        agent.clone(),
        BridgeChannels {
            id,
            pushes: tx,
            model_queries,
        },
    );
    (
        BridgeRegistration {
            d: d.clone(),
            agent,
            id,
        },
        rx,
        model_rx,
    )
}

pub(crate) async fn scoped_models(d: &Daemon, agent: &AgentId) -> Result<ScopedModels> {
    const UNAVAILABLE: &str =
        "Pi scoped models unavailable for this agent (requires a live scoped-model bridge)";
    if !d.rpc_live(agent)? {
        return Err(UNAVAILABLE.into());
    }
    let (reply, rx) = oneshot::channel();
    let id = {
        let s = d.deliveries.state.lock().unwrap();
        let bridge = s.bridges.get(agent).ok_or(UNAVAILABLE)?;
        bridge
            .model_queries
            .try_send(reply)
            .map_err(|_| UNAVAILABLE)?;
        bridge.id
    };
    // An older bridge ignores this additive notification; do not fall back
    // to Pi's full catalogue when it cannot answer.
    let scope = tokio::time::timeout(Duration::from_secs(2), rx)
        .await
        .ok()
        .and_then(|result| result.ok())
        .flatten()
        .ok_or(UNAVAILABLE)?;
    if !d.rpc_live(agent)?
        || d.deliveries
            .state
            .lock()
            .unwrap()
            .bridges
            .get(agent)
            .is_none_or(|bridge| bridge.id != id)
    {
        return Err(UNAVAILABLE.into());
    }
    Ok(scope)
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
            .is_none_or(|workspace| !workspace.state.is_active())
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
        .is_some_and(|bridge| !bridge.pushes.is_closed());
    recipient(d, parent, bridge_live).map(|recipient| recipient.is_some())
}

pub fn start(d: Arc<Daemon>) {
    tokio::spawn(async move {
        loop {
            if let Err(e) = pump(&d) {
                eprintln!("demid: deliveries: {e}");
            }
            tokio::time::sleep(DELIVERY_PUMP_TICK_INTERVAL).await;
        }
    });
}
/// The claims retain their typed reservations and registry commits while the
/// transport waits for acceptance. Merely enqueueing a batch is not acceptance.
/// One parent's push carries its pending results and requests together.
#[derive(Default)]
struct PushClaim {
    results: Option<Claim>,
    requests: Option<RequestClaim>,
}

impl PushClaim {
    /// The headless prompt: results, then requests, as one text.
    fn text(&self) -> String {
        envelope::format_batch(
            self.results.as_ref().map_or(&[][..], |c| &c.deliveries),
            self.requests.as_ref().map_or(&[][..], |c| &c.requests),
        )
    }

    /// Optional display metadata for a headless push, never a delivery gate.
    fn project_result(&self, parent: &AgentId) -> Option<ProjectResultProvenance> {
        if self.requests.is_some() {
            return None;
        }
        self.results.as_ref()?.project_result(parent)
    }

    fn commit(&self) {
        if let Some(claim) = &self.results
            && let Err(e) = claim.commit(DeliveryState::Delivered)
        {
            eprintln!("demid: deliveries: {e}");
        }
        if let Some(claim) = &self.requests
            && let Err(e) = claim.commit()
        {
            eprintln!("demid: request routes: {e}");
        }
    }

    /// The bridge's protocol has one claim notification per kind, each
    /// acknowledged on its own; the bridge itself joins what Pi gets.
    fn bridge_batches(self) -> Vec<(BridgeBatch, oneshot::Receiver<()>, PushClaim)> {
        let mut out = Vec::new();
        if let Some(claim) = self.results {
            let (accepted, rx) = oneshot::channel();
            let batch = BridgeBatch::Deliveries {
                deliveries: claim.deliveries.clone(),
                accepted,
            };
            out.push((
                batch,
                rx,
                PushClaim {
                    results: Some(claim),
                    requests: None,
                },
            ));
        }
        if let Some(claim) = self.requests {
            let (accepted, rx) = oneshot::channel();
            let batch = BridgeBatch::Requests {
                requests: claim.requests.clone(),
                accepted,
            };
            out.push((
                batch,
                rx,
                PushClaim {
                    results: None,
                    requests: Some(claim),
                },
            ));
        }
        out
    }
}

enum PushTarget {
    Headless,
    Bridge(mpsc::UnboundedSender<BridgeBatch>),
}

fn push_target(d: &Daemon, s: &State, parent: &AgentId) -> Result<Option<PushTarget>> {
    if s.backing_off(parent) {
        return Ok(None);
    }
    let bridge = s
        .bridges
        .get(parent)
        .filter(|bridge| !bridge.pushes.is_closed());
    Ok(match recipient(d, parent, bridge.is_some())? {
        // A busy parent gets everything that settled meanwhile at once,
        // as one new turn, once it is idle (DESIGN §5 Push).
        Some(Recipient::Headless)
            if d.existing_handle(parent)
                .is_some_and(|h| h.holds_deliveries()) =>
        {
            None
        }
        Some(Recipient::Headless) => Some(PushTarget::Headless),
        Some(Recipient::Bridge) => Some(PushTarget::Bridge(bridge.unwrap().pushes.clone())),
        None => None,
    })
}

fn push_batch(d: Arc<Daemon>, parent: AgentId, target: PushTarget, claim: PushClaim) {
    match target {
        PushTarget::Bridge(tx) => {
            for (batch, rx, claim) in claim.bridge_batches() {
                let (d, parent, tx) = (d.clone(), parent.clone(), tx.clone());
                tokio::spawn(async move {
                    let accepted = tx.send(batch).is_ok() && rx.await.is_ok();
                    settle_push(&d, &parent, accepted, claim);
                });
            }
        }
        PushTarget::Headless => {
            tokio::spawn(async move {
                let (reply, rx) = oneshot::channel();
                let accepted = match d.handle(&parent) {
                    Ok(h)
                        if h.tx
                            .send(Cmd::Deliver {
                                text: claim.text(),
                                provenance: claim.project_result(&parent),
                                reply,
                            })
                            .is_ok() =>
                    {
                        // Cmd::Deliver replies on the correlated harness receipt
                        // (queued follow-ups wait for consumption), not a shim write.
                        matches!(rx.await, Ok(Ok(())))
                    }
                    _ => false,
                };
                settle_push(&d, &parent, accepted, claim);
            });
        }
    }
}

/// Keep reservations through acceptance and commit. Failed/refused writes or
/// cancellation drop the claim so a later pump can retry.
fn settle_push(d: &Daemon, parent: &AgentId, accepted: bool, claim: PushClaim) {
    pushed(d, parent, accepted);
    if accepted {
        claim.commit();
    }
}

fn pump(d: &Arc<Daemon>) -> Result<()> {
    let mut s = d.deliveries.state.lock().unwrap();
    let mut groups: HashMap<AgentId, (Vec<DeliveryId>, Vec<RoutedRequest>)> = HashMap::new();
    for route in d.reg.pending_push_routes()? {
        if s.reserved.contains(&route.id) {
            continue;
        }
        let mut waiting = false;
        for scope in s.waits.values() {
            if covers(d, scope, &route.worker)? {
                waiting = true;
                break;
            }
        }
        if !waiting {
            groups.entry(route.parent).or_default().0.push(route.id);
        }
    }
    for (parent, request) in d.reg.pending_request_routes()? {
        if !s.reserved_requests.contains(&request.request.id) {
            groups.entry(parent).or_default().1.push(request);
        }
    }
    for (parent, (ids, requests)) in groups {
        let Some(target) = push_target(d, &s, &parent)? else {
            continue;
        };
        let deliveries = d.reg.pending_push_deliveries(&parent, &ids)?;
        if deliveries.is_empty() && requests.is_empty() {
            continue;
        }
        let mut claim = PushClaim::default();
        if !deliveries.is_empty() {
            s.reserved.extend(deliveries.iter().map(|v| v.id.clone()));
            claim.results = Some(Claim {
                d: d.clone(),
                deliveries,
                owner_message: false,
            });
        }
        if !requests.is_empty() {
            s.reserved_requests
                .extend(requests.iter().map(|r| r.request.id.clone()));
            claim.requests = Some(RequestClaim {
                d: d.clone(),
                requests,
            });
        }
        push_batch(d.clone(), parent, target, claim);
    }
    Ok(())
}

/// How an agent's queued message reads in a row preview or the owner's
/// draft: `from <name>: <body>`; other text unchanged.
pub fn queued_text(text: &str) -> String {
    match envelope::parse_agent_message(text) {
        Some((name, body)) => format!("from {name}: {body}"),
        None => text.to_owned(),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::daemon::test_support::{director_record, record, scratch_daemon, settle};
    use demi_adapters::driver::Settlement;
    use demi_protocol::ids::Timestamp;

    #[test]
    fn queued_agent_messages_read_as_their_sender_and_body() {
        let text = envelope::format_agent_message("a&b", &AgentId("A1".into()), "fix it\nmore");
        assert_eq!(queued_text(&text), "from a&b: fix it\nmore");
        assert_eq!(queued_text("my own\ntext"), "my own\ntext");
        assert_eq!(
            queued_text("<agent-message from=\"x\">"),
            "<agent-message from=\"x\">"
        );
    }

    fn delivery(id: &str) -> Delivery {
        Delivery {
            id: id.into(),
            worker_id: "W1".into(),
            worker_name: "worker".into(),
            parent_id: Some("P1".into()),
            turn: 1,
            status: TurnStatus::Done,
            text: String::new(),
            truncated: false,
            error: None,
            usage: None,
            owner_prompt: None,
            settled_at: Timestamp(1),
        }
    }

    fn delivery_batch(ids: &[&str]) -> (BridgeBatch, oneshot::Receiver<()>) {
        let (accepted, receiver) = oneshot::channel();
        (
            BridgeBatch::Deliveries {
                deliveries: ids.iter().map(|id| delivery(id)).collect(),
                accepted,
            },
            receiver,
        )
    }

    fn routed_request(id: &str) -> RoutedRequest {
        RoutedRequest {
            request: crate::daemon::test_support::question(id, &"W1".into(), 1),
            agent_name: "worker".into(),
        }
    }

    #[tokio::test]
    async fn wait_evidence_does_not_change_reservation_owner_return_or_consumption() {
        use demi_protocol::event::{AgentEvent, QueuedMessage};
        use demi_protocol::meta::Origin;

        let (_temp, d) = scratch_daemon();
        let root = director_record("root".into());
        d.reg.insert_agent(&root).unwrap();
        let child = |id: &str, parent: &AgentId| {
            let mut row = record(id.into());
            row.parent_id = Some(parent.clone());
            row.spec.parent_id = row.parent_id.clone();
            d.reg.insert_agent(&row).unwrap();
            row
        };
        let lead = child("lead", &root.id);
        let subagent = child("subagent", &lead.id);
        settle(&d.reg, &lead, 1, TurnStatus::Done, "lead settled");
        settle(&d.reg, &subagent, 1, TurnStatus::Done, "not a direct lead");
        let poll = |ids| {
            wait(
                d.clone(),
                Some(root.id.clone()),
                WaitParams {
                    ids,
                    timeout_ms: Some(0),
                },
            )
        };
        let mixed = poll(None).await.unwrap();
        assert_eq!(mixed.deliveries.len(), 2);
        assert_eq!(mixed.project_result(&root.id), None);
        drop(mixed);

        let lead_ids = || Some(vec![lead.id.clone()]);
        let pure = poll(lead_ids()).await.unwrap();
        assert_eq!(
            pure.project_result(&root.id),
            Some(ProjectResultProvenance {
                root_id: root.id.clone(),
                lead_id: lead.id.clone(),
            })
        );
        let reserved = poll(lead_ids()).await.unwrap();
        assert!(reserved.deliveries.is_empty());
        assert_eq!(reserved.project_result(&root.id), None);
        drop(pure);

        d.reg.apply_live_event(
            &root.id,
            &AgentEvent::Queue(vec![QueuedMessage {
                text: "owner steer".into(),
                follow_up: false,
                origin: Some(Origin::Human),
            }]),
        );
        let owner_return = poll(lead_ids()).await.unwrap();
        assert!(owner_return.owner_message);
        assert_eq!(owner_return.deliveries.len(), 1);
        assert_eq!(owner_return.project_result(&root.id), None);
        owner_return.commit(DeliveryState::Claimed).unwrap();
        drop(owner_return);
        let nested = poll(None).await.unwrap();
        assert_eq!(nested.deliveries.len(), 1);
        assert_eq!(nested.deliveries[0].worker_id, subagent.id);
        assert_eq!(nested.project_result(&root.id), None);
    }

    #[tokio::test]
    async fn one_exact_nested_settlement_projects_as_its_parent_child_edge() {
        let (_temp, d) = scratch_daemon();
        let root = director_record("root".into());
        d.reg.insert_agent(&root).unwrap();
        let mut lead = record("lead".into());
        lead.parent_id = Some(root.id.clone());
        lead.spec.parent_id = lead.parent_id.clone();
        d.reg.insert_agent(&lead).unwrap();
        let mut first = record("first-child".into());
        first.parent_id = Some(lead.id.clone());
        first.spec.parent_id = first.parent_id.clone();
        d.reg.insert_agent(&first).unwrap();
        let mut second = record("second-child".into());
        second.parent_id = Some(lead.id.clone());
        second.spec.parent_id = second.parent_id.clone();
        d.reg.insert_agent(&second).unwrap();

        let settle_canonical = |child: &crate::registry::AgentRecord, seq: u64| {
            d.reg
                .settle(
                    child,
                    1,
                    seq,
                    Timestamp(seq),
                    Settlement {
                        source_message_id: Some(format!("assistant-{seq}")),
                        text: format!("result {seq}"),
                        status: TurnStatus::Done,
                        error: None,
                        usage: None,
                    },
                    None,
                )
                .unwrap();
        };
        settle_canonical(&first, 1);
        let one = wait(
            d.clone(),
            Some(lead.id.clone()),
            WaitParams {
                ids: Some(vec![first.id.clone()]),
                timeout_ms: Some(0),
            },
        )
        .await
        .unwrap();
        assert_eq!(one.deliveries.len(), 1);
        assert_eq!(
            one.project_result(&lead.id),
            Some(ProjectResultProvenance {
                root_id: lead.id.clone(),
                lead_id: first.id.clone(),
            })
        );
        drop(one);

        // A canonical settlement mixed with another result is not one exact
        // source, even when both share the same live lead edge.
        settle_canonical(&second, 2);
        let mixed = wait(
            d.clone(),
            Some(lead.id.clone()),
            WaitParams {
                ids: Some(vec![first.id.clone(), second.id.clone()]),
                timeout_ms: Some(0),
            },
        )
        .await
        .unwrap();
        assert_eq!(mixed.deliveries.len(), 2);
        assert_eq!(mixed.project_result(&lead.id), None);
        drop(mixed);

        // Old or uncorrelated results do not gain provenance from their
        // current ancestry alone, including when mixed with a canonical row.
        let mut legacy = record("legacy-child".into());
        legacy.parent_id = Some(lead.id.clone());
        legacy.spec.parent_id = legacy.parent_id.clone();
        d.reg.insert_agent(&legacy).unwrap();
        settle(&d.reg, &legacy, 3, TurnStatus::Done, "legacy");
        let stale_mixed = wait(
            d.clone(),
            Some(lead.id.clone()),
            WaitParams {
                ids: Some(vec![first.id.clone(), legacy.id.clone()]),
                timeout_ms: Some(0),
            },
        )
        .await
        .unwrap();
        assert_eq!(stale_mixed.deliveries.len(), 2);
        assert_eq!(stale_mixed.project_result(&lead.id), None);
        drop(stale_mixed);
        let plain = wait(
            d.clone(),
            Some(lead.id.clone()),
            WaitParams {
                ids: Some(vec![legacy.id.clone()]),
                timeout_ms: Some(0),
            },
        )
        .await
        .unwrap();
        assert_eq!(plain.project_result(&lead.id), None);

        // A root replacement retargets direct delivery metadata but does not
        // carry frozen child proof onto the new lead lane.
        let first_row = d
            .reg
            .pending_deliveries()
            .unwrap()
            .into_iter()
            .find(|row| row.worker_id == first.id)
            .unwrap();
        let replacement = director_record("replacement-root".into());
        d.reg
            .replace_director(&root.id, &replacement, None, None)
            .unwrap();
        let stale = Claim {
            d: d.clone(),
            deliveries: vec![first_row],
            owner_message: false,
        };
        assert_eq!(stale.project_result(&lead.id), None);
    }

    #[test]
    fn only_pure_new_successes_from_one_live_lead_are_project_result_mail() {
        let (_temp, d) = scratch_daemon();
        let root = director_record("root".into());
        d.reg.insert_agent(&root).unwrap();
        let lead = |id: &str| {
            let mut row = record(id.into());
            row.parent_id = Some(root.id.clone());
            row.spec.parent_id = row.parent_id.clone();
            d.reg.insert_agent(&row).unwrap();
            row
        };
        let l = lead("lead");
        let peer = lead("peer");
        settle(&d.reg, &l, 1, TurnStatus::Done, "one");
        settle(&d.reg, &l, 2, TurnStatus::Done, "two");
        settle(&d.reg, &peer, 1, TurnStatus::Done, "another lead");
        settle(&d.reg, &l, 3, TurnStatus::Error, "failed");
        settle(&d.reg, &l, 4, TurnStatus::Done, "");
        let rows = d.reg.pending_deliveries().unwrap();
        let claim = |deliveries: Vec<Delivery>, requests| PushClaim {
            results: Some(Claim {
                d: d.clone(),
                deliveries,
                owner_message: false,
            }),
            requests,
        };
        let both = claim(rows[..2].to_vec(), None);
        assert_eq!(
            both.project_result(&root.id),
            Some(ProjectResultProvenance {
                root_id: root.id.clone(),
                lead_id: l.id,
            })
        );
        assert_eq!(both.text(), envelope::format_batch(&rows[..2], &[]));
        assert_eq!(both.project_result(&"unknown".into()), None);
        for incompatible in &rows[2..] {
            assert_eq!(
                claim(vec![rows[0].clone(), incompatible.clone()], None).project_result(&root.id),
                None
            );
        }
        let mut missing = rows[0].clone();
        missing.id = "missing-settlement-time-proof".into();
        assert_eq!(claim(vec![missing], None).project_result(&root.id), None);
        let requests = vec![routed_request("request")];
        let mixed = claim(
            rows[..2].to_vec(),
            Some(RequestClaim {
                d: d.clone(),
                requests: requests.clone(),
            }),
        );
        assert_eq!(mixed.project_result(&root.id), None);
        assert_eq!(mixed.text(), envelope::format_batch(&rows[..2], &requests));
    }

    pub(crate) fn attach_parent(d: &Daemon, parent: &crate::registry::AgentRecord) {
        let mut lease = crate::attach::Lease::new(&d.cfg, parent, false);
        lease.status.state = LeaseState::Attached;
        d.reg.save_lease(&parent.id, &lease).unwrap();
    }

    pub(crate) fn durable_delivery_state(d: &Daemon, id: &DeliveryId) -> String {
        rusqlite::Connection::open_with_flags(
            d.cfg.paths.db(),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap()
        .query_row(
            "SELECT state FROM result_routes WHERE result_id = ?1",
            [&id.0],
            |row| row.get(0),
        )
        .unwrap()
    }

    pub(crate) fn pump_once(d: &Arc<Daemon>) {
        pump(d).unwrap();
    }

    fn seed_pushes(d: &Arc<Daemon>) -> (BridgeRegistration, mpsc::UnboundedReceiver<BridgeBatch>) {
        let parent = record("P1".into());
        d.reg.insert_agent(&parent).unwrap();
        let mut worker = record("W1".into());
        worker.parent_id = Some(parent.id.clone());
        worker.spec.parent_id = worker.parent_id.clone();
        d.reg.insert_agent(&worker).unwrap();
        crate::daemon::test_support::settle(&d.reg, &worker, 1, TurnStatus::Done, "result");
        d.reg
            .open_request(&routed_request("R1").request, 1)
            .unwrap();
        attach_parent(d, &parent);
        let (registration, pushes, _) = bridge(d.clone(), parent.id);
        (registration, pushes)
    }

    #[tokio::test]
    async fn push_does_not_load_parentless_pending_facts_and_owner_wait_still_claims() {
        let (_temp, d) = scratch_daemon();
        let (_registration, _rx) = seed_pushes(&d);
        let owner_worker = record("owner-worker".into());
        d.reg.insert_agent(&owner_worker).unwrap();
        settle(&d.reg, &owner_worker, 1, TurnStatus::Done, "owner result");
        let id = DeliveryId(format!("{}/1/1", owner_worker.id));

        // A valid SQL payload that cannot be decoded as a delivery. If the
        // pump loads every pending result before filtering, this blocks the
        // unrelated routed result above. Test-only corruption, then restore.
        let db = rusqlite::Connection::open(d.cfg.paths.db()).unwrap();
        let set_status = |status: &str| {
            db.execute(
                "UPDATE turn_results SET payload=json_set(payload,'$.status',?1) WHERE id=?2",
                rusqlite::params![status, id.0],
            )
            .unwrap();
        };
        set_status("not a turn status");
        assert!(d.reg.pending_deliveries().is_err());
        assert!(pump(&d).is_ok());
        assert_eq!(d.deliveries.state.lock().unwrap().reserved.len(), 1);
        assert_eq!(durable_delivery_state(&d, &id), "pending");
        set_status("done");

        let params = WaitParams {
            ids: Some(vec![owner_worker.id.clone()]),
            timeout_ms: Some(0),
        };
        let claim = wait(d.clone(), None, params.clone()).await.unwrap();
        assert_eq!(claim.deliveries.len(), 1);
        assert_eq!(claim.deliveries[0].id, id);
        assert!(claim.deliveries[0].parent_id.is_none());
        assert_eq!(claim.deliveries[0].text, "owner result");
        claim.commit(DeliveryState::Claimed).unwrap();
        drop(claim);
        assert!(
            wait(d.clone(), None, params)
                .await
                .unwrap()
                .deliveries
                .is_empty()
        );
        assert_eq!(durable_delivery_state(&d, &id), "claimed");
        assert_eq!(
            d.reg.result(&owner_worker.id, true).unwrap().unwrap().text,
            "owner result"
        );
    }

    async fn reservations_released(d: &Daemon, results: bool, requests: bool) {
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                {
                    let s = d.deliveries.state.lock().unwrap();
                    if (!results || s.reserved.is_empty())
                        && (!requests || s.reserved_requests.is_empty())
                    {
                        break;
                    }
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("push task must release its typed reservations");
    }

    #[tokio::test]
    async fn push_batches_hold_typed_claims_until_ack_and_release_unaccepted_batches() {
        for accept_results in [true, false] {
            let (_temp, d) = scratch_daemon();
            let (_registration, mut rx) = seed_pushes(&d);
            pump(&d).unwrap();
            let first = rx.recv().await.unwrap();
            let second = rx.recv().await.unwrap();
            let (results, requests) = match (first, second) {
                (
                    results @ BridgeBatch::Deliveries { .. },
                    requests @ BridgeBatch::Requests { .. },
                )
                | (
                    requests @ BridgeBatch::Requests { .. },
                    results @ BridgeBatch::Deliveries { .. },
                ) => (results, requests),
                _ => panic!("expected one batch of each kind"),
            };
            {
                let s = d.deliveries.state.lock().unwrap();
                assert_eq!(s.reserved.len(), 1);
                assert_eq!(s.reserved_requests.len(), 1);
            }
            // Bridge enqueue alone must neither commit nor release either claim.
            assert_eq!(d.reg.pending_deliveries().unwrap().len(), 1);
            assert_eq!(d.reg.pending_request_routes().unwrap().len(), 1);
            pump(&d).unwrap();
            assert!(
                rx.try_recv().is_err(),
                "reserved batches cannot be reoffered"
            );

            let (accepted, refused) = if accept_results {
                (results, requests)
            } else {
                (requests, results)
            };
            match accepted {
                BridgeBatch::Deliveries { accepted, .. }
                | BridgeBatch::Requests { accepted, .. } => accepted.send(()).unwrap(),
            }
            reservations_released(&d, accept_results, !accept_results).await;
            {
                let s = d.deliveries.state.lock().unwrap();
                assert_eq!(s.reserved.len(), usize::from(!accept_results));
                assert_eq!(s.reserved_requests.len(), usize::from(accept_results));
            }
            assert_eq!(
                d.reg.pending_deliveries().unwrap().len(),
                usize::from(!accept_results)
            );
            assert_eq!(
                d.reg.pending_request_routes().unwrap().len(),
                usize::from(accept_results)
            );
            assert_eq!(d.reg.open_requests(None).unwrap().len(), 1);
            drop(refused);
            reservations_released(&d, true, true).await;
            assert!(
                d.deliveries
                    .state
                    .lock()
                    .unwrap()
                    .backoff
                    .contains_key(&AgentId("P1".into()))
            );
            assert_eq!(
                d.reg.pending_deliveries().unwrap().len(),
                usize::from(!accept_results)
            );
            assert_eq!(
                d.reg.pending_request_routes().unwrap().len(),
                usize::from(accept_results)
            );
        }
    }

    async fn poll_pending<F: std::future::Future>(future: std::pin::Pin<&mut F>) {
        tokio::select! {
            biased;
            _ = future => panic!("native wait must remain pending"),
            _ = std::future::ready(()) => {}
        }
    }

    fn assert_wait_scope(
        d: &Daemon,
        count: usize,
        caller: Option<&AgentId>,
        ids: Option<&[AgentId]>,
    ) {
        let state = d.deliveries.state.lock().unwrap();
        assert_eq!(state.waits.len(), count);
        assert!(
            state
                .waits
                .values()
                .any(|scope| scope.caller.as_ref() == caller && scope.ids.as_deref() == ids)
        );
    }

    #[tokio::test]
    async fn native_wait_coverage_filters_results_but_not_request_pushes() {
        for drop_scoped_first in [true, false] {
            check_wait_coverage_drop_order(drop_scoped_first).await;
        }
    }

    async fn check_wait_coverage_drop_order(drop_scoped_first: bool) {
        let (_temp, d) = scratch_daemon();
        let mut parent = record("P1".into());
        parent.lifecycle = demi_protocol::agent::Lifecycle::Attached;
        d.reg.insert_agent(&parent).unwrap();
        attach_parent(&d, &parent);
        let (_bridge, mut rx, _models) = bridge(d.clone(), parent.id.clone());
        let mut worker = record("W1".into());
        worker.parent_id = Some(parent.id.clone());
        worker.spec.parent_id = worker.parent_id.clone();
        d.reg.insert_agent(&worker).unwrap();
        let mut waiting = Box::pin(wait(
            d.clone(),
            Some(parent.id.clone()),
            WaitParams {
                ids: Some(vec![worker.id.clone()]),
                timeout_ms: None,
            },
        ));
        let ids = Some(std::slice::from_ref(&worker.id));
        poll_pending(waiting.as_mut()).await;
        assert_wait_scope(&d, 1, Some(&parent.id), ids);
        let mut human = Box::pin(wait(d.clone(), None, WaitParams::default()));
        poll_pending(human.as_mut()).await;
        assert_wait_scope(&d, 2, Some(&parent.id), ids);
        assert_wait_scope(&d, 2, None, None);

        settle(&d.reg, &worker, 1, TurnStatus::Done, "result");
        let expected = d.reg.pending_deliveries().unwrap();
        let [row] = expected.as_slice() else {
            panic!("expected the exact child settlement")
        };
        assert_eq!(row.id, DeliveryId::from("W1/1/1"));
        assert_eq!(row.worker_id, worker.id);
        assert_eq!(row.parent_id.as_ref(), Some(&parent.id));
        assert_eq!(row.turn, 1);
        let request = routed_request("R1");
        d.reg.open_request(&request.request, 1).unwrap();
        {
            let s = d.deliveries.state.lock().unwrap();
            assert!(matches!(
                push_target(&d, &s, &parent.id).unwrap(),
                Some(PushTarget::Bridge(_))
            ));
        }

        // Race the pump ahead of the waiter, without polling the waiter again.
        pump(&d).unwrap();
        assert!(
            !d.deliveries
                .state
                .lock()
                .unwrap()
                .reserved
                .contains(&row.id),
            "push reserved a covered result"
        );
        assert_eq!(durable_delivery_state(&d, &row.id), "pending");
        let batch = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .unwrap()
            .unwrap();
        let BridgeBatch::Requests { requests, accepted } = batch else {
            panic!("the covered result must not displace the request push")
        };
        assert_eq!(requests[0].request.id, request.request.id);
        accepted.send(()).unwrap();
        reservations_released(&d, true, true).await;
        assert!(rx.try_recv().is_err());
        assert_eq!(d.reg.pending_deliveries().unwrap(), expected);

        let remaining = if drop_scoped_first {
            drop(waiting);
            assert_wait_scope(&d, 1, None, None);
            human
        } else {
            drop(human);
            assert_wait_scope(&d, 1, Some(&parent.id), ids);
            waiting
        };
        pump(&d).unwrap();
        assert!(
            !d.deliveries
                .state
                .lock()
                .unwrap()
                .reserved
                .contains(&row.id),
            "one surviving wait must still cover the result (drop scoped first: {drop_scoped_first})"
        );
        assert_eq!(durable_delivery_state(&d, &row.id), "pending");
        assert!(rx.try_recv().is_err());

        drop(remaining);
        assert!(d.deliveries.state.lock().unwrap().waits.is_empty());
        pump(&d).unwrap();
        let batch = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .unwrap()
            .unwrap();
        let BridgeBatch::Deliveries {
            deliveries,
            accepted,
        } = batch
        else {
            panic!("the same result must be pushable once coverage is dropped")
        };
        assert_eq!(deliveries, expected);
        assert!(
            d.deliveries
                .state
                .lock()
                .unwrap()
                .reserved
                .contains(&row.id)
        );
        assert_eq!(durable_delivery_state(&d, &row.id), "pending");
        accepted.send(()).unwrap();
        reservations_released(&d, true, true).await;
        assert_eq!(durable_delivery_state(&d, &row.id), "delivered");
        pump(&d).unwrap();
        assert!(d.deliveries.state.lock().unwrap().reserved.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn first_polled_default_wait_covers_grandchild_not_unrelated_result() {
        let (_temp, d) = scratch_daemon();
        let root = director_record("root".into());
        let unrelated = record("unrelated".into());
        d.reg.insert_agent(&root).unwrap();
        d.reg.insert_agent(&unrelated).unwrap();
        let mut waiting = Box::pin(wait(
            d.clone(),
            Some(root.id.clone()),
            WaitParams::default(),
        ));
        poll_pending(waiting.as_mut()).await;
        assert_wait_scope(&d, 1, Some(&root.id), None);
        // The default scope must include descendants dispatched after wait
        // registration, not just the tree present at the first poll.
        let mut child = record("child".into());
        child.parent_id = Some(root.id.clone());
        child.spec.parent_id = child.parent_id.clone();
        d.reg.insert_agent(&child).unwrap();
        let mut grandchild = record("grandchild".into());
        grandchild.parent_id = Some(child.id.clone());
        grandchild.spec.parent_id = grandchild.parent_id.clone();
        grandchild.depth = 2;
        d.reg.insert_agent(&grandchild).unwrap();

        settle(&d.reg, &unrelated, 1, TurnStatus::Done, "outside the tree");
        assert!(
            tokio::time::timeout(WAIT_POLL_INTERVAL * 2, waiting.as_mut())
                .await
                .is_err(),
            "identity default wait must ignore an already-settled unrelated result"
        );
        assert_wait_scope(&d, 1, Some(&root.id), None);
        let owner_claim = wait(
            d.clone(),
            None,
            WaitParams {
                ids: Some(vec![unrelated.id.clone()]),
                timeout_ms: Some(0),
            },
        )
        .await
        .unwrap();
        let outside = DeliveryId::from("unrelated/1/1");
        assert_eq!(owner_claim.ids(), std::slice::from_ref(&outside));
        assert_eq!(owner_claim.deliveries[0].turn, 1);
        owner_claim.commit(DeliveryState::Claimed).unwrap();
        drop(owner_claim);
        assert_eq!(durable_delivery_state(&d, &outside), "claimed");
        assert_wait_scope(&d, 1, Some(&root.id), None);

        settle(&d.reg, &grandchild, 2, TurnStatus::Done, "in the tree");
        let claim = tokio::time::timeout(WAIT_POLL_INTERVAL * 2, waiting)
            .await
            .expect("the identity's default wait must claim a grandchild")
            .unwrap();
        let nested = DeliveryId::from("grandchild/1/2");
        assert_eq!(claim.ids(), std::slice::from_ref(&nested));
        assert_eq!(claim.deliveries[0].worker_id, grandchild.id);
        assert_eq!(claim.deliveries[0].parent_id.as_ref(), Some(&child.id));
        assert_eq!(claim.deliveries[0].turn, 1);
        assert!(d.deliveries.state.lock().unwrap().waits.is_empty());
        claim.commit(DeliveryState::Claimed).unwrap();
        drop(claim);
        assert_eq!(durable_delivery_state(&d, &nested), "claimed");
        assert!(d.deliveries.state.lock().unwrap().reserved.is_empty());
    }

    #[test]
    fn push_backoff_is_per_parent_capped_and_cleared_only_on_acceptance() {
        let (_temp, d) = scratch_daemon();
        let parent = AgentId("P1".into());
        let other = AgentId("P2".into());
        pushed(&d, &other, false);
        for millis in [200, 400, 800, 1600, 2000, 2000] {
            pushed(&d, &parent, false);
            let s = d.deliveries.state.lock().unwrap();
            assert_eq!(s.backoff[&parent].1, Duration::from_millis(millis));
            assert_eq!(s.backoff[&other].1, BACKOFF_FIRST);
        }
        pushed(&d, &parent, true);
        let s = d.deliveries.state.lock().unwrap();
        assert!(!s.backoff.contains_key(&parent));
        assert!(s.backoff.contains_key(&other));
    }

    #[test]
    fn bridge_ack_is_connection_scoped_one_shot_and_preserves_partial_acceptance() {
        let (deliveries, mut accepted_deliveries) = delivery_batch(&["D1", "D2"]);
        let (accepted_requests, mut requests_rx) = oneshot::channel();
        let requests = BridgeBatch::Requests {
            requests: vec![routed_request("R1")],
            accepted: accepted_requests,
        };
        let mut batches = HashMap::from([
            ("delivery-token".to_owned(), deliveries),
            ("request-token".to_owned(), requests),
        ]);

        assert!(!acknowledge_bridge_batch(&mut batches, "foreign-token"));
        assert!(!acknowledge_bridge_batch(&mut batches, ""));
        assert_eq!(batches.len(), 2, "a failed token must retain both batches");
        assert!(matches!(
            accepted_deliveries.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Empty)
        ));
        assert!(matches!(
            requests_rx.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Empty)
        ));

        assert!(acknowledge_bridge_batch(&mut batches, "delivery-token"));
        assert_eq!(accepted_deliveries.try_recv(), Ok(()));
        assert!(
            matches!(
                requests_rx.try_recv(),
                Err(tokio::sync::oneshot::error::TryRecvError::Empty)
            ),
            "accepting one kind cannot commit the other kind"
        );
        assert_eq!(batches.len(), 1);
        assert!(!acknowledge_bridge_batch(&mut batches, "delivery-token"));
        assert!(acknowledge_bridge_batch(&mut batches, "request-token"));
        assert_eq!(requests_rx.try_recv(), Ok(()));
        assert!(batches.is_empty());
    }
}
