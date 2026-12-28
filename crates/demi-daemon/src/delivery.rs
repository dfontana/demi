//! Result arbitration. Reservations are memory-only: loss of a connection or
//! daemon releases them, never a persisted in-flight state that can strand work.
//! The same live bridge registration routes read-only session scope queries.
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use demi_protocol::attach::LeaseState;
use demi_protocol::control::ScopedModels;
use demi_protocol::delivery::{
    BridgeClaim, BridgeClaimKind, Delivery, MAX_WAIT_MS, TurnStatus, WaitParams, WaitResult,
};
use demi_protocol::envelope;
use demi_protocol::ids::{AgentId, DeliveryId, RequestId};
use demi_protocol::interaction::RoutedRequest;
use demi_protocol::meta::{
    CoordinationNotice, CoordinationNoticeKind, Origin, ProjectResultProvenance,
};
use tokio::sync::{mpsc, oneshot};

use crate::agent::Cmd;
use crate::daemon::Daemon;
use crate::registry::{DeliveryState, PendingResultRoute, RequestState, RoutePlan};
use crate::util::Result;

mod handoffs;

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
    follow_through: handoffs::FollowThrough,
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

    /// Plan against the same unreserved metadata under the router guard.
    /// Push only yields to waits eligible to claim the exact result.
    fn available_routes(
        &self,
        d: &Daemon,
        plan: RoutePlan,
    ) -> Result<impl Iterator<Item = PendingResultRoute> + '_> {
        Ok(d.reg
            .pending_result_routes(plan)?
            .into_iter()
            .filter(|route| !self.reserved.contains(&route.id)))
    }

    fn reserve(
        &mut self,
        d: &Arc<Daemon>,
        caller: Option<&AgentId>,
        batch: Batch,
        mut permits: RoutePermits,
    ) -> Reservation {
        self.follow_through.reserve(d, caller, &batch);
        self.reserved.extend(batch.delivery_ids().cloned());
        self.reserved_requests.extend(batch.request_ids().cloned());
        // Loading result rows rechecks pending state and destination. A
        // permit for a selected ID that did not survive must not be offered.
        let ids: HashSet<_> = batch.delivery_ids().collect();
        permits.deliveries.retain(|id, _| ids.contains(id));
        Reservation {
            d: Arc::downgrade(d),
            batch,
            permits,
        }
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
    project_epochs: HashMap<AgentId, u64>,
}

#[derive(Default)]
struct Batch {
    deliveries: Vec<Delivery>,
    requests: Vec<RoutedRequest>,
}

impl Batch {
    fn delivery_ids(&self) -> impl Iterator<Item = &DeliveryId> {
        self.deliveries.iter().map(|row| &row.id)
    }

    fn request_ids(&self) -> impl Iterator<Item = &RequestId> {
        self.requests.iter().map(|row| &row.request.id)
    }

    /// Classify outside the router lock. This is display evidence, never a
    /// gate or an additional delivery transition.
    fn project_result(&self, d: &Daemon, parent: &AgentId) -> Option<ProjectResultProvenance> {
        if !self.requests.is_empty() {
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
            && d.reg.all_in_live_lead_lane(
                parent,
                lead,
                &self.delivery_ids().cloned().collect::<Vec<_>>(),
            )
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
            && d.reg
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

#[derive(Default)]
struct RoutePermits {
    deliveries: HashMap<DeliveryId, crate::authority::Permit>,
    requests: HashMap<RequestId, crate::authority::Permit>,
}

/// Holds typed rows from selection under the router lock through their
/// transport-specific receipt. Drop releases them even without a receipt.
struct Reservation {
    // A queued bridge batch must not keep its own router alive via the channel.
    d: Weak<Daemon>,
    batch: Batch,
    permits: RoutePermits,
}

impl Reservation {
    fn commit_deliveries(&self, d: &Daemon, state: DeliveryState) -> Result<()> {
        if self.batch.deliveries.is_empty() {
            return Ok(());
        }
        d.reg.delivery_state(
            &self.batch.delivery_ids().cloned().collect::<Vec<_>>(),
            state,
        )
    }

    fn finish_push(&self, parent: &AgentId, accepted: bool) {
        let Some(d) = self.d.upgrade() else { return };
        pushed(&d, parent, accepted);
        if !accepted {
            return;
        }
        if let Err(e) = self.commit_deliveries(&d, DeliveryState::Delivered) {
            eprintln!("demid: deliveries: {e}");
        }
        if !self.batch.requests.is_empty()
            && let Err(e) = d.reg.mark_request_routes_delivered(
                &self.batch.request_ids().cloned().collect::<Vec<_>>(),
            )
        {
            eprintln!("demid: request routes: {e}");
        }
    }

    /// The bridge acknowledges each kind separately. Move each reserved
    /// row and its permit into the claim that will actually write it.
    fn split_for_bridge(mut self) -> impl Iterator<Item = Self> {
        let requests =
            (!self.batch.deliveries.is_empty() && !self.batch.requests.is_empty()).then(|| Self {
                d: self.d.clone(),
                permits: RoutePermits {
                    requests: std::mem::take(&mut self.permits.requests),
                    ..RoutePermits::default()
                },
                batch: Batch {
                    requests: std::mem::take(&mut self.batch.requests),
                    ..Batch::default()
                },
            });
        std::iter::once(self).chain(requests)
    }

    fn retain_live_requests(&mut self, d: &Daemon, requests: Vec<RoutedRequest>) {
        let live: HashSet<_> = requests.iter().map(|row| &row.request.id).collect();
        {
            let mut s = d.deliveries.state.lock().unwrap();
            for id in self.batch.request_ids().filter(|id| !live.contains(*id)) {
                s.reserved_requests.remove(id);
            }
        }
        self.permits.requests.retain(|id, _| live.contains(id));
        self.batch.requests = requests;
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        let Some(d) = self.d.upgrade() else { return };
        let mut s = d.deliveries.state.lock().unwrap();
        for id in self.batch.delivery_ids() {
            s.reserved.remove(id);
        }
        for id in self.batch.request_ids() {
            s.reserved_requests.remove(id);
        }
    }
}

pub struct WaitClaim {
    reservation: Reservation,
    caller: Option<AgentId>,
    /// The wait ended because the owner's message is queued for the caller.
    pub owner_message: bool,
    agent_message: bool,
}

impl WaitClaim {
    pub(crate) fn deliveries(&self) -> &[Delivery] {
        &self.reservation.batch.deliveries
    }

    fn project_result(&self, parent: &AgentId) -> Option<ProjectResultProvenance> {
        if self.owner_message || self.agent_message {
            return None;
        }
        let d = self.reservation.d.upgrade()?;
        self.reservation.batch.project_result(&d, parent)
    }

    pub(crate) fn result(&self, caller: Option<&AgentId>) -> WaitResult {
        WaitResult {
            rendered_results: envelope::format_results(self.deliveries()),
            deliveries: self.deliveries().to_vec(),
            owner_message: self.owner_message,
            agent_message: self.agent_message,
            project_result: caller.and_then(|parent| self.project_result(parent)),
        }
    }

    /// Only a complete wait socket write claims the reserved results.
    pub(crate) fn commit(self) -> Result<()> {
        let d = self
            .reservation
            .d
            .upgrade()
            .ok_or("daemon closed before wait commit")?;
        self.reservation
            .commit_deliveries(&d, DeliveryState::Claimed)?;
        // An identity-bound client may also claim results outside an active
        // turn. Such a claim cannot make a later run responsible for them.
        if let Some(caller) = &self.caller
            && !self.deliveries().is_empty()
            && d.reg.agent(caller).is_ok_and(|a| {
                a.is_some_and(|a| a.is_root_director() && a.run_status.is_mid_turn())
            })
        {
            d.deliveries.accepted(
                caller,
                &self
                    .reservation
                    .batch
                    .delivery_ids()
                    .cloned()
                    .collect::<Vec<_>>(),
                self.agent_message || self.owner_message,
            );
        }
        Ok(())
    }
}

/// One kind of reserved rows, carried directly to the bridge connection.
/// Dropping an unacknowledged batch retries it with the parent's push backoff.
pub(crate) fn live_requests(d: &Daemon, requests: &[RoutedRequest]) -> Result<Vec<RoutedRequest>> {
    let mut live = Vec::new();
    for routed in requests {
        match d.reg.request(&routed.request.id)? {
            Some((request, RequestState::Open)) if request.agent_id == routed.request.agent_id => {
                live.push(RoutedRequest {
                    request,
                    agent_name: routed.agent_name.clone(),
                });
            }
            // The answer still may fail and return to Open. Do not commit a
            // delivery with this undecided route removed from the batch.
            Some((_, RequestState::Answering)) => return Err("request decision in flight".into()),
            _ => {}
        }
    }
    Ok(live)
}

pub struct BridgeBatch {
    reservation: Reservation,
    parent: AgentId,
    accepted: bool,
    return_note: Option<(crate::registry::ReturnNote, crate::authority::Permit)>,
    offer: Option<String>,
}

impl BridgeBatch {
    /// Persist an exact lease-bound may-write marker. A bridge disconnect
    /// cannot prove an already staged native follow-up will not arrive.
    fn record_admission(&mut self, d: &Daemon, token: &str) -> Result<()> {
        let permits = &self.reservation.permits;
        let leads: std::collections::BTreeSet<_> = permits
            .deliveries
            .values()
            .chain(permits.requests.values())
            .chain(self.return_note.iter().map(|(_, permit)| permit))
            .flat_map(|permit| permit.leads())
            .cloned()
            .collect();
        if leads.is_empty() {
            return Ok(());
        }
        let lease = d
            .reg
            .lease(&self.parent)?
            .filter(|lease| lease.status.state == LeaseState::Attached)
            .ok_or("the attached delivery recipient changed before admission")?;
        d.reg.record_bridge_offer(
            token,
            &lease.status.lease_id,
            &leads.into_iter().collect::<Vec<_>>(),
        )?;
        self.offer = Some(token.into());
        Ok(())
    }

    /// Use the same surviving request rows for formatting, fencing, and
    /// acknowledgement. The canonical Inbox still wins if a request closes
    /// after its notice has already been offered.
    pub(crate) fn admit(&mut self, d: &Daemon, token: String) -> Result<Option<BridgeClaim>> {
        if !self.reservation.batch.requests.is_empty() {
            let Ok(requests) = live_requests(d, &self.reservation.batch.requests) else {
                return Ok(None);
            };
            self.reservation.retain_live_requests(d, requests);
            if self.reservation.batch.requests.is_empty() {
                return Ok(None);
            }
        }
        self.record_admission(d, &token)?;
        Ok(Some(self.claim(token)))
    }

    fn claim(&self, token: String) -> BridgeClaim {
        if let Some((note, _)) = &self.return_note {
            return BridgeClaim {
                kind: if note.decision {
                    BridgeClaimKind::OwnerDecision
                } else {
                    BridgeClaimKind::Handback
                },
                token,
                text: note.text.clone(),
            };
        }
        let batch = &self.reservation.batch;
        let (kind, text) = if batch.requests.is_empty() {
            (
                BridgeClaimKind::Deliveries,
                envelope::format_results(&batch.deliveries),
            )
        } else {
            (
                BridgeClaimKind::Requests,
                envelope::format_requests(&batch.requests),
            )
        };
        BridgeClaim { kind, token, text }
    }

    pub(crate) fn accept(mut self) {
        self.accepted = true;
        if let Some(token) = &self.offer
            && let Some(d) = self.reservation.d.upgrade()
            && let Err(e) = d.reg.finish_bridge_offer(token)
        {
            eprintln!("demid: bridge offer receipt: {e}");
        }
        if let Some((note, _)) = &self.return_note {
            if let Some(d) = self.reservation.d.upgrade() {
                finish_note(&d, note, true);
            }
        } else {
            self.reservation.finish_push(&self.parent, true);
        }
    }
}

impl Drop for BridgeBatch {
    fn drop(&mut self) {
        if !self.accepted {
            if let Some((note, _)) = &self.return_note {
                if let Some(d) = self.reservation.d.upgrade() {
                    finish_note(&d, note, false);
                }
            } else {
                self.reservation.finish_push(&self.parent, false);
            }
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
    coordination: bool,
    pushes: mpsc::UnboundedSender<BridgeBatch>,
    model_queries: mpsc::Sender<ScopeQuery>,
}

pub struct BridgeRegistration {
    d: Arc<Daemon>,
    agent: AgentId,
    id: u64,
}
impl BridgeRegistration {
    pub(crate) fn current(&self) -> bool {
        self.d
            .deliveries
            .state
            .lock()
            .unwrap()
            .bridges
            .get(&self.agent)
            .is_some_and(|bridge| bridge.id == self.id)
    }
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

fn covers_worker(d: &Daemon, scope: &Scope, worker: &AgentId) -> Result<bool> {
    if let Some(caller) = &scope.caller
        && let Some(project) = d.reg.authority(worker)?
        && !d
            .reg
            .authority(caller)?
            .is_some_and(|a| a.lead_id == project.lead_id)
        && (project.handler == demi_protocol::authority::ProjectHandler::Owner
            || scope
                .project_epochs
                .get(&project.lead_id)
                .copied()
                .unwrap_or(0)
                != project.revision)
    {
        return Ok(false);
    }
    if let Some(ids) = &scope.ids {
        return Ok(ids.contains(worker));
    }
    // Identity-bound waits cover descendants, not unrelated agents. A human
    // defaults to the whole tree. Resolve from current rows, including children
    // dispatched after the wait began.
    let Some(caller) = &scope.caller else {
        return Ok(true);
    };
    d.reg.in_subtree(caller, worker, false)
}

fn covers_result(d: &Daemon, scope: &Scope, route: &PendingResultRoute) -> Result<bool> {
    if let (Some(caller), Some(lead)) = (&scope.caller, &route.private_lead)
        && !d.reg.accepts_private(caller, lead)?
    {
        return Ok(false);
    }
    covers_worker(d, scope, &route.worker)
}

#[cfg(test)]
pub async fn wait(d: Arc<Daemon>, caller: Option<AgentId>, p: WaitParams) -> Result<WaitClaim> {
    let epochs = wait_epochs(&d, caller.as_ref())?;
    wait_admitted(d, caller, p, epochs).await
}

pub(crate) fn wait_epochs(d: &Daemon, caller: Option<&AgentId>) -> Result<HashMap<AgentId, u64>> {
    if caller.is_some() {
        d.reg.project_epochs()
    } else {
        Ok(HashMap::new())
    }
}

pub(crate) async fn wait_admitted(
    d: Arc<Daemon>,
    caller: Option<AgentId>,
    p: WaitParams,
    project_epochs: HashMap<AgentId, u64>,
) -> Result<WaitClaim> {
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
                project_epochs,
            },
        );
        WaitRegistration { d: d.clone(), id }
    };
    let deadline = tokio::time::Instant::now() + Duration::from_millis(ms);
    loop {
        {
            let mut s = d.deliveries.state.lock().unwrap();
            let scope = &s.waits[&registration.id];
            if let Some(selected) = &scope.ids
                && !selected.is_empty()
            {
                let mut eligible = false;
                for worker in selected {
                    if covers_worker(&d, scope, worker)? {
                        eligible = true;
                        break;
                    }
                }
                if !eligible {
                    return Err(
                        "the selected project authority changed; start a new wait if needed".into(),
                    );
                }
            }
            let mut ids = Vec::new();
            let mut permits = RoutePermits::default();
            for route in s.available_routes(&d, RoutePlan::Wait)? {
                if !covers_result(&d, scope, &route)? {
                    continue;
                }
                if let Ok(permit) = d.reg.coordination.admit_delivery(
                    &d.reg,
                    caller.as_ref(),
                    &route.worker,
                    route.private_lead.as_ref(),
                    None,
                    false,
                ) {
                    // Recheck the epoch and scope acquired before creating the claim.
                    if covers_result(&d, scope, &route)? {
                        ids.push(route.id.clone());
                        permits.deliveries.insert(route.id, permit);
                    }
                }
            }
            let deliveries = d.reg.load_pending_deliveries(&ids, None)?;
            // The caller's queued steer can only arrive once its tool call
            // returns. It can wake this wait independently of the result filter.
            let steer = caller
                .as_ref()
                .and_then(|caller| d.reg.wait_steer_origin(caller, p.wake_on_steer));
            if !deliveries.is_empty() || steer.is_some() || tokio::time::Instant::now() >= deadline
            {
                let reservation = s.reserve(
                    &d,
                    caller.as_ref(),
                    Batch {
                        deliveries,
                        ..Batch::default()
                    },
                    permits,
                );
                return Ok(WaitClaim {
                    reservation,
                    caller,
                    owner_message: steer == Some(Origin::Human),
                    agent_message: matches!(steer, Some(Origin::Agent | Origin::Director)),
                });
            }
        }
        tokio::time::sleep_until(deadline.min(tokio::time::Instant::now() + WAIT_POLL_INTERVAL))
            .await;
    }
}

#[cfg(test)]
pub fn bridge(
    d: Arc<Daemon>,
    agent: AgentId,
) -> (
    BridgeRegistration,
    mpsc::UnboundedReceiver<BridgeBatch>,
    mpsc::Receiver<ScopeQuery>,
) {
    register_bridge(d, agent, true)
}

pub(crate) fn register_bridge(
    d: Arc<Daemon>,
    agent: AgentId,
    coordination: bool,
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
            coordination,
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
        // as one new turn, once it is idle.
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

fn push_batch(parent: AgentId, target: PushTarget, reservation: Reservation) {
    match target {
        PushTarget::Bridge(tx) => {
            for reservation in reservation.split_for_bridge() {
                let _ = tx.send(BridgeBatch {
                    reservation,
                    parent: parent.clone(),
                    accepted: false,
                    return_note: None,
                    offer: None,
                });
            }
        }
        PushTarget::Headless => {
            tokio::spawn(async move {
                let (reply, rx) = oneshot::channel();
                let Some(d) = reservation.d.upgrade() else {
                    return;
                };
                let batch = &reservation.batch;
                let accepted = match d.handle(&parent) {
                    Ok(h)
                        if h.tx
                            .send(Cmd::Deliver {
                                text: envelope::format_results(&batch.deliveries),
                                result_ids: batch.delivery_ids().cloned().collect(),
                                requests: batch.requests.clone(),
                                source: batch
                                    .project_result(&d, &parent)
                                    .map(crate::agent::DeliverySource::ProjectResult),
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
                reservation.finish_push(&parent, accepted);
            });
        }
    }
}

fn finish_note(d: &Daemon, note: &crate::registry::ReturnNote, acknowledged: bool) {
    if let Err(e) = d.reg.finish_return_note(note, acknowledged) {
        eprintln!("demid: handback note receipt: {e}");
    }
    d.publish_replayed_row(&note.lead);
}

fn pump_return_notes(d: &Arc<Daemon>) -> Result<()> {
    for note in d.reg.queued_returns()? {
        // Reserve the exact lead-to-director boundary from staging through
        // receipt. The registry changes queued -> attempting before any IO.
        let Ok(permit) = d.reg.coordination.admit_delivery(
            &d.reg,
            Some(&note.director),
            &note.lead,
            None,
            None,
            true,
        ) else {
            continue;
        };
        let target = {
            let s = d.deliveries.state.lock().unwrap();
            match push_target(d, &s, &note.director)? {
                Some(PushTarget::Bridge(_))
                    if !s
                        .bridges
                        .get(&note.director)
                        .is_some_and(|b| b.coordination) =>
                {
                    // A surviving older extension cannot decode this claim.
                    // Do not admit or consume the durable note. It is still
                    // queued; reattach with the matching bridge or retake.
                    None
                }
                target => target,
            }
        };
        let Some(target) = target else {
            continue;
        };
        if !d.reg.begin_return_note(&note)? {
            continue;
        }
        match target {
            PushTarget::Bridge(tx) => {
                let parent = note.director.clone();
                let _ = tx.send(BridgeBatch {
                    reservation: Reservation {
                        d: Arc::downgrade(d),
                        batch: Batch::default(),
                        permits: RoutePermits::default(),
                    },
                    parent,
                    accepted: false,
                    return_note: Some((note, permit)),
                    offer: None,
                });
            }
            PushTarget::Headless => {
                let d = d.clone();
                tokio::spawn(async move {
                    let _permit = permit;
                    let (reply, rx) = oneshot::channel();
                    let accepted = match d.handle(&note.director) {
                        Ok(h)
                            if h.tx
                                .send(Cmd::Deliver {
                                    text: note.text.clone(),
                                    result_ids: Vec::new(),
                                    requests: Vec::new(),
                                    source: Some(crate::agent::DeliverySource::Coordination(
                                        CoordinationNotice {
                                            director_id: note.director.clone(),
                                            lead_id: note.lead.clone(),
                                            kind: if note.decision {
                                                CoordinationNoticeKind::AnsweredOnce
                                            } else {
                                                CoordinationNoticeKind::Handback
                                            },
                                        },
                                    )),
                                    reply,
                                })
                                .is_ok() =>
                        {
                            matches!(rx.await, Ok(Ok(())))
                        }
                        _ => false,
                    };
                    finish_note(&d, &note, accepted);
                });
            }
        }
    }
    Ok(())
}

fn pump(d: &Arc<Daemon>) -> Result<()> {
    // Reservations outlive the state guard; dropping one reacquires the lock.
    let mut pushes = Vec::new();
    let mut s = d.deliveries.state.lock().unwrap();
    // Only consider handoffs already present when selection starts. A lead
    // settling mid-pump must still get its normal routing opportunity.
    let pending = d.reg.pending_handoffs();
    let mut waiting = HashSet::new();
    type Group = (Vec<DeliveryId>, Vec<RoutedRequest>, RoutePermits);
    let mut groups: HashMap<AgentId, Group> = HashMap::new();
    'route: for route in s.available_routes(d, RoutePlan::Push)? {
        for scope in s.waits.values() {
            if covers_result(d, scope, &route)? {
                if scope.caller.is_some() && scope.caller == route.parent {
                    waiting.insert(route.id.clone());
                }
                continue 'route;
            }
        }
        let Some(parent) = route.parent else { continue };
        if let Ok(permit) = d.reg.coordination.admit_delivery(
            &d.reg,
            Some(&parent),
            &route.worker,
            route.private_lead.as_ref(),
            None,
            true,
        ) {
            let group = groups.entry(parent).or_default();
            group.0.push(route.id.clone());
            group.2.deliveries.insert(route.id, permit);
        }
    }
    for (parent, request) in d.reg.pending_request_routes()? {
        if !s.reserved_requests.contains(&request.request.id)
            && let Ok(permit) = d.reg.coordination.admit_delivery(
                &d.reg,
                Some(&parent),
                &request.request.agent_id,
                None,
                Some(&request.request.id),
                true,
            )
        {
            let group = groups.entry(parent).or_default();
            group.2.requests.insert(request.request.id.clone(), permit);
            group.1.push(request);
        }
    }
    let result: Result<()> =
        groups
            .into_iter()
            .try_for_each(|(parent, (ids, requests, permits))| {
                if let Some(target) = push_target(d, &s, &parent)? {
                    let deliveries = d.reg.load_pending_deliveries(&ids, Some(&parent))?;
                    if !deliveries.is_empty() || !requests.is_empty() {
                        let batch = Batch {
                            deliveries,
                            requests,
                        };
                        let reservation = s.reserve(d, Some(&parent), batch, permits);
                        pushes.push((parent, target, reservation));
                    }
                } else if !ids.is_empty()
                    && d.rpc_live(&parent)?
                    && d.existing_handle(&parent)
                        .is_some_and(|h| h.holds_deliveries())
                {
                    // Leave a brief opportunity for an already working
                    // director to enter wait and take this exact result.
                    // Busy alone never extends that grace.
                    waiting.extend(ids);
                }
                Ok(())
            });
    let changes = pending.and_then(|rows| s.handoff_changes(d, rows, &waiting));
    // Even on a lookup error, send any reservations already staged. A
    // refused bridge send may drop the batch immediately, outside the lock.
    drop(s);
    for (parent, target, reservation) in pushes {
        push_batch(parent, target, reservation);
    }
    if let Err(e) = changes.and_then(|changes| handoffs::publish(d, changes)) {
        eprintln!("demid: handoffs: {e}");
    }
    result?;
    pump_return_notes(d)
}

#[cfg(test)]
mod live_tests;

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::daemon::test_support::{director_record, record, scratch_daemon, settle};
    use demi_adapters::driver::Settlement;
    use demi_protocol::ids::Timestamp;

    #[test]
    fn owner_pasted_mail_stays_literal_in_queue_previews() {
        use demi_protocol::{
            event::{AgentEvent, QueuedMessage},
            meta::Origin,
        };

        let (_temp, d) = scratch_daemon();
        let target = record("target".into());
        d.reg.insert_agent(&target).unwrap();
        let text = envelope::format_agent_message("a&b", &"other".into(), "body\nmore");
        let queue = [
            Some(Origin::Human),
            None,
            Some(Origin::Agent),
            Some(Origin::Director),
        ]
        .into_iter()
        .map(|origin| QueuedMessage {
            text: text.clone(),
            follow_up: false,
            origin,
        })
        .collect();
        d.reg
            .apply_live_event(&target.id, &AgentEvent::Queue(queue));
        let row = d.reg.row(&target).unwrap();
        let preview = row
            .queued
            .iter()
            .map(|q| q.text.as_str())
            .collect::<Vec<_>>();
        let literal = text.lines().next().unwrap();
        assert_eq!(
            preview,
            [literal, literal, "from a&b: body", "from a&b: body"]
        );
    }

    fn routed_request(id: &str) -> RoutedRequest {
        RoutedRequest {
            request: crate::daemon::test_support::question(id, &"W1".into(), 1),
            agent_name: "worker".into(),
        }
    }

    #[tokio::test]
    async fn wait_claims_scoped_results_without_project_evidence_when_a_steer_is_queued() {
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
        let poll = |ids, wake_on_steer| {
            wait(
                d.clone(),
                Some(root.id.clone()),
                WaitParams {
                    ids,
                    timeout_ms: Some(0),
                    wake_on_steer,
                },
            )
        };
        let mixed = poll(None, false).await.unwrap();
        assert_eq!(mixed.deliveries().len(), 2);
        assert_eq!(mixed.project_result(&root.id), None);
        drop(mixed);

        let lead_ids = || Some(vec![lead.id.clone()]);
        let pure = poll(lead_ids(), false).await.unwrap();
        assert_eq!(
            pure.project_result(&root.id),
            Some(ProjectResultProvenance {
                root_id: root.id.clone(),
                lead_id: lead.id.clone(),
            })
        );
        let reserved = poll(lead_ids(), false).await.unwrap();
        assert!(reserved.deliveries().is_empty());
        assert_eq!(reserved.project_result(&root.id), None);
        drop(pure);

        let agent_steer = QueuedMessage {
            text: "steer from an agent".into(),
            follow_up: false,
            origin: Some(Origin::Agent),
        };
        d.reg
            .apply_live_event(&root.id, &AgentEvent::Queue(vec![agent_steer.clone()]));
        let agent_return = poll(lead_ids(), true).await.unwrap();
        let result = agent_return.result(Some(&root.id));
        assert!(result.agent_message);
        assert!(!result.owner_message);
        assert_eq!(result.project_result, None);
        assert_eq!(result.deliveries.len(), 1);
        assert_eq!(result.deliveries[0].worker_id, lead.id);
        drop(agent_return); // an unwritten response must not consume the result

        d.reg.apply_live_event(
            &root.id,
            &AgentEvent::Queue(vec![
                agent_steer,
                QueuedMessage {
                    text: "owner steer".into(),
                    follow_up: false,
                    origin: Some(Origin::Human),
                },
            ]),
        );
        let owner_return = poll(lead_ids(), true).await.unwrap();
        let result = owner_return.result(Some(&root.id));
        assert!(result.owner_message);
        assert!(!result.agent_message);
        assert_eq!(result.deliveries.len(), 1);
        assert_eq!(result.project_result, None);
        owner_return.commit().unwrap();
        let nested = poll(None, false).await.unwrap();
        assert_eq!(nested.deliveries().len(), 1);
        assert_eq!(nested.deliveries()[0].worker_id, subagent.id);
        assert_eq!(nested.project_result(&root.id), None);
    }

    #[tokio::test]
    async fn wait_wakes_only_for_trusted_steers_in_the_callers_harness_queue() {
        use demi_protocol::event::{AgentEvent, QueuedMessage};

        let (_temp, d) = scratch_daemon();
        let caller = director_record("caller".into());
        let mut selected = record("selected".into());
        selected.parent_id = Some(caller.id.clone());
        selected.spec.parent_id = selected.parent_id.clone();
        d.reg.insert_agent(&caller).unwrap();
        d.reg.insert_agent(&selected).unwrap();
        let queued = |origin, follow_up| QueuedMessage {
            text: envelope::format_agent_message("agent", &"outside-selection".into(), "steer"),
            origin,
            follow_up,
        };
        let params = |wake_on_steer| WaitParams {
            ids: Some(vec![selected.id.clone()]),
            wake_on_steer,
            ..WaitParams::default()
        };
        // A steer to the selected worker does not wake the caller. Nor does
        // a steer to the caller still held outside the harness for compaction.
        d.reg.apply_live_event(
            &selected.id,
            &AgentEvent::Queue(vec![queued(Some(Origin::Agent), false)]),
        );
        d.reg.set_live_compaction_queue(
            &caller.id,
            &[crate::admission::Prompt {
                text: "not yet in Pi".into(),
                mode: demi_protocol::daemon::SendMode::Steer,
                origin: Origin::Director,
                files: None,
            }],
        );
        d.reg.apply_live_event(
            &caller.id,
            &AgentEvent::Queue(vec![
                queued(None, false), // agent-looking text without attribution
                queued(Some(Origin::Demi), false),
                queued(Some(Origin::Harness), false),
                queued(Some(Origin::Agent), true),
                queued(Some(Origin::Director), true),
                queued(Some(Origin::Human), true),
            ]),
        );
        let mut waiting = Box::pin(wait(d.clone(), Some(caller.id.clone()), params(true)));
        poll_pending(waiting.as_mut()).await;

        for origin in [Origin::Agent, Origin::Director] {
            d.reg.apply_live_event(
                &caller.id,
                &AgentEvent::Queue(vec![queued(Some(origin), false)]),
            );
            let claim = tokio::time::timeout(Duration::from_secs(2), waiting)
                .await
                .expect("trusted steer did not wake the wait")
                .unwrap();
            assert!(claim.result(Some(&caller.id)).agent_message);
            assert!(claim.deliveries().is_empty());
            claim.commit().unwrap();
            waiting = Box::pin(wait(d.clone(), Some(caller.id.clone()), params(true)));
        }
        let mut opted_out = Box::pin(wait(d.clone(), Some(caller.id.clone()), params(false)));
        poll_pending(opted_out.as_mut()).await;
        let mut owner_caller = Box::pin(wait(d.clone(), None, params(true)));
        poll_pending(owner_caller.as_mut()).await;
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
                        report: None,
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
                ..WaitParams::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(one.deliveries().len(), 1);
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
                ..WaitParams::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(mixed.deliveries().len(), 2);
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
                ..WaitParams::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(stale_mixed.deliveries().len(), 2);
        assert_eq!(stale_mixed.project_result(&lead.id), None);
        drop(stale_mixed);
        let plain = wait(
            d.clone(),
            Some(lead.id.clone()),
            WaitParams {
                ids: Some(vec![legacy.id.clone()]),
                timeout_ms: Some(0),
                ..WaitParams::default()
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
        let stale = Batch {
            deliveries: vec![first_row],
            ..Batch::default()
        };
        assert_eq!(stale.project_result(&d, &lead.id), None);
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
        let project_result = |deliveries, requests| {
            Batch {
                deliveries,
                requests,
            }
            .project_result(&d, &root.id)
        };
        assert_eq!(
            project_result(rows[..2].to_vec(), vec![]),
            Some(ProjectResultProvenance {
                root_id: root.id.clone(),
                lead_id: l.id,
            })
        );
        assert_eq!(
            Batch {
                deliveries: rows[..2].to_vec(),
                ..Batch::default()
            }
            .project_result(&d, &"unknown".into()),
            None
        );
        for incompatible in &rows[2..] {
            assert_eq!(
                project_result(vec![rows[0].clone(), incompatible.clone()], vec![]),
                None
            );
        }
        let mut missing = rows[0].clone();
        missing.id = "missing-settlement-time-proof".into();
        assert_eq!(project_result(vec![missing], vec![]), None);
        assert_eq!(
            project_result(rows[..2].to_vec(), vec![routed_request("request")]),
            None
        );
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

    fn set_result_status(d: &Daemon, id: &DeliveryId, status: &str) {
        rusqlite::Connection::open(d.cfg.paths.db())
            .unwrap()
            .execute(
                "UPDATE turn_results SET payload=json_set(payload,'$.status',?1) WHERE id=?2",
                rusqlite::params![status, id.0],
            )
            .unwrap();
    }

    #[tokio::test]
    async fn scoped_wait_skips_unselected_and_reserved_payloads_in_route_order() {
        let (_temp, d) = scratch_daemon();
        let root = record("root".into());
        d.reg.insert_agent(&root).unwrap();
        let seed = |id: &str, in_scope, text| {
            let mut worker = record(id.into());
            if in_scope {
                worker.parent_id = Some(root.id.clone());
                worker.spec.parent_id = worker.parent_id.clone();
            }
            d.reg.insert_agent(&worker).unwrap();
            settle(&d.reg, &worker, 1, TurnStatus::Done, text);
            (worker.id, DeliveryId(format!("{id}/1/1")))
        };
        let (reserved_worker, reserved_id) = seed("reserved", true, "reserved");
        let (_, first) = seed("z-first", true, "first");
        let (_, outside) = seed("outside", false, "outside");
        let (_, second) = seed("a-second", true, "second");
        let poll = |caller, ids| {
            wait(
                d.clone(),
                caller,
                WaitParams {
                    ids,
                    timeout_ms: Some(0),
                    ..WaitParams::default()
                },
            )
        };
        let reserved = poll(None, Some(vec![reserved_worker])).await.unwrap();
        assert_eq!(reserved.deliveries()[0].id, reserved_id);

        // Neither an already-reserved descendant nor an unrelated owner-only
        // result belongs in this native wait. Make either decode attempt fail.
        set_result_status(&d, &reserved_id, "invalid for reserved result");
        set_result_status(&d, &outside, "invalid for unrelated result");
        assert!(d.reg.pending_deliveries().is_err());
        let claim = poll(Some(root.id.clone()), None).await.unwrap();
        assert_eq!(
            claim.reservation.batch.delivery_ids().collect::<Vec<_>>(),
            [&first, &second]
        );
        claim.commit().unwrap();
        assert_eq!(durable_delivery_state(&d, &first), "claimed");
        assert_eq!(durable_delivery_state(&d, &second), "claimed");
        assert_eq!(durable_delivery_state(&d, &reserved_id), "pending");
        assert_eq!(durable_delivery_state(&d, &outside), "pending");

        set_result_status(&d, &reserved_id, "done");
        set_result_status(&d, &outside, "done");
        drop(reserved); // No socket receipt: the first result is claimable again.
        let all = poll(None, None).await.unwrap();
        assert_eq!(
            all.reservation.batch.delivery_ids().collect::<Vec<_>>(),
            [&reserved_id, &outside]
        );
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
        set_result_status(&d, &id, "not a turn status");
        assert!(d.reg.pending_deliveries().is_err());
        assert!(pump(&d).is_ok());
        assert_eq!(d.deliveries.state.lock().unwrap().reserved.len(), 1);
        assert_eq!(durable_delivery_state(&d, &id), "pending");
        set_result_status(&d, &id, "done");

        let params = WaitParams {
            ids: Some(vec![owner_worker.id.clone()]),
            timeout_ms: Some(0),
            ..WaitParams::default()
        };
        let claim = wait(d.clone(), None, params.clone()).await.unwrap();
        assert_eq!(claim.deliveries().len(), 1);
        assert_eq!(claim.deliveries()[0].id, id);
        assert!(claim.deliveries()[0].parent_id.is_none());
        assert_eq!(claim.deliveries()[0].text, "owner result");
        claim.commit().unwrap();
        assert!(
            wait(d.clone(), None, params)
                .await
                .unwrap()
                .deliveries()
                .is_empty()
        );
        assert_eq!(durable_delivery_state(&d, &id), "claimed");
        assert_eq!(
            d.reg.result(&owner_worker.id, true).unwrap().unwrap().text,
            "owner result"
        );
    }

    fn assert_reserved(d: &Daemon, deliveries: usize, requests: usize) {
        let s = d.deliveries.state.lock().unwrap();
        assert_eq!(s.reserved.len(), deliveries);
        assert_eq!(s.reserved_requests.len(), requests);
    }

    #[test]
    fn push_batches_hold_typed_claims_until_ack_and_release_unaccepted_batches() {
        for accept_results in [true, false] {
            let (_temp, d) = scratch_daemon();
            let (_registration, mut rx) = seed_pushes(&d);
            pump(&d).unwrap();
            let results = rx.try_recv().unwrap();
            let requests = rx.try_recv().unwrap();
            assert_eq!(results.claim("d".into()).kind, BridgeClaimKind::Deliveries);
            assert_eq!(requests.claim("r".into()).kind, BridgeClaimKind::Requests);
            assert_reserved(&d, 1, 1);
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
            accepted.accept();
            assert_reserved(
                &d,
                usize::from(!accept_results),
                usize::from(accept_results),
            );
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
            assert_reserved(&d, 0, 0);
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

    #[tokio::test(start_paused = true)]
    async fn queued_bridge_batches_release_on_disconnect_without_retaining_daemon() {
        let (_temp, d) = scratch_daemon();
        let (registration, rx) = seed_pushes(&d);
        let parent = "P1".into();
        pump(&d).unwrap();
        assert_reserved(&d, 1, 1);

        let (replacement, mut next, _) = bridge(d.clone(), parent);
        drop(registration);
        drop(rx); // Queued (not yet sent on the wire), so neither kind was accepted.
        assert_reserved(&d, 0, 0);
        assert_eq!(d.reg.pending_deliveries().unwrap().len(), 1);
        assert_eq!(d.reg.pending_request_routes().unwrap().len(), 1);
        pump(&d).unwrap();
        assert!(next.try_recv().is_err(), "disconnect retains push backoff");
        tokio::time::advance(BACKOFF_MAX).await;
        pump(&d).unwrap();
        assert_reserved(&d, 1, 1);
        assert_eq!(
            next.len(),
            2,
            "the replacement receives both unaccepted kinds"
        );

        let weak = Arc::downgrade(&d);
        drop(replacement);
        drop(d);
        assert!(
            weak.upgrade().is_none(),
            "queued batches must not own the daemon"
        );
        drop(next);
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
                ..WaitParams::default()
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
        let mut request = routed_request("R1");
        request.agent_name = worker.name.clone();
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
        let notice = batch.claim("request".into());
        assert_eq!(notice.kind, BridgeClaimKind::Requests);
        assert_eq!(notice.text, envelope::format_requests(&[request]));
        batch.accept();
        assert_reserved(&d, 0, 0);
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
        let notice = batch.claim("delivery".into());
        assert_eq!(notice.kind, BridgeClaimKind::Deliveries);
        assert_eq!(notice.text, envelope::format_results(&expected));
        assert!(
            d.deliveries
                .state
                .lock()
                .unwrap()
                .reserved
                .contains(&row.id)
        );
        assert_eq!(durable_delivery_state(&d, &row.id), "pending");
        batch.accept();
        assert_reserved(&d, 0, 0);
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
                ..WaitParams::default()
            },
        )
        .await
        .unwrap();
        let outside = DeliveryId::from("unrelated/1/1");
        let [row] = owner_claim.deliveries() else {
            panic!("expected one owner claim")
        };
        assert_eq!(row.id, outside);
        assert_eq!(row.turn, 1);
        owner_claim.commit().unwrap();
        assert_eq!(durable_delivery_state(&d, &outside), "claimed");
        assert_wait_scope(&d, 1, Some(&root.id), None);

        settle(&d.reg, &grandchild, 2, TurnStatus::Done, "in the tree");
        let claim = tokio::time::timeout(WAIT_POLL_INTERVAL * 2, waiting)
            .await
            .expect("the identity's default wait must claim a grandchild")
            .unwrap();
        let nested = DeliveryId::from("grandchild/1/2");
        let [row] = claim.deliveries() else {
            panic!("expected one descendant claim")
        };
        assert_eq!(row.id, nested);
        assert_eq!(row.worker_id, grandchild.id);
        assert_eq!(row.parent_id.as_ref(), Some(&child.id));
        assert_eq!(row.turn, 1);
        assert!(d.deliveries.state.lock().unwrap().waits.is_empty());
        claim.commit().unwrap();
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
}
