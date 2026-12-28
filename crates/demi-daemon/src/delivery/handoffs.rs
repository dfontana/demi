//! The normal result router gets the first opportunity to resolve a delegated
//! blocker. Only receipt of *this* result can extend that opportunity through
//! an active director turn. No delivery state is changed here.

use super::{AgentId, Batch, Daemon, DeliveryId, RequestId, RequestState, Result, Router, State};
use crate::registry::PendingHandoff;
use demi_protocol::agent::Lifecycle;
use demi_protocol::authority::ProjectHandler;
use demi_protocol::project::HandoffTarget;
use std::collections::{HashMap, HashSet};
use std::time::Duration;
use tokio::time::Instant;

/// An unacknowledged offer (including to an attached bridge) is not proof
/// anyone is acting. Bound its grace even if the transport stops responding.
const OFFER_GRACE: Duration = Duration::from_secs(2);

#[cfg(test)]
mod tests;

#[derive(Default)]
pub(super) struct FollowThrough {
    offers: HashMap<DeliveryId, Offer>,
    /// One unambiguous accepted result in this turn, or None for mixed
    /// input. A second wait is just as ambiguous as a multi-result batch.
    pickup: HashMap<AgentId, Option<DeliveryId>>,
    /// An actual new decision paged the owner on this result's behalf.
    /// Keep coverage through settlement so fallback does not page twice.
    covered: HashMap<DeliveryId, HashSet<RequestId>>,
    /// Once visible, even a late pickup keeps the item under owner review.
    /// Temporarily yield only to an actual decision on that delivery turn.
    hidden: HashSet<DeliveryId>,
}

struct Offer {
    director: AgentId,
    lead: AgentId,
    since: Instant,
    accepted: bool,
    single: bool,
}

impl FollowThrough {
    pub(super) fn reserve(&mut self, d: &Daemon, caller: Option<&AgentId>, batch: &Batch) {
        let Some(caller) = caller else { return };
        for result in &batch.deliveries {
            if result.parent_id.as_ref() == Some(caller)
                && d.reg.handoff_pending(&result.worker_id).unwrap_or(false)
            {
                let offer = self
                    .offers
                    .entry(result.id.clone())
                    .or_insert_with(|| Offer {
                        director: caller.clone(),
                        lead: result.worker_id.clone(),
                        since: Instant::now(),
                        accepted: false,
                        single: false,
                    });
                offer.single = batch.deliveries.len() == 1 && batch.requests.is_empty();
            }
        }
    }
}

impl Router {
    /// A transport reservation alone is never evidence that the director
    /// received the result. Observe live headless consumption or a committed
    /// wait before considering any later native question in this same turn.
    pub(crate) fn accepted(&self, recipient: &AgentId, results: &[DeliveryId], mixed: bool) {
        let mut state = self.state.lock().unwrap();
        let f = &mut state.follow_through;
        let mut single = None;
        for id in results {
            if let Some(offer) = f.offers.get_mut(id)
                && &offer.director == recipient
            {
                offer.accepted = true;
                if !mixed && results.len() == 1 && offer.single {
                    single = Some(id.clone());
                }
            }
        }
        f.pickup
            .entry(recipient.clone())
            .and_modify(|s| *s = None)
            .or_insert(single);
    }

    pub(crate) fn native_decision(&self, agent: &AgentId, request: &RequestId) -> Option<AgentId> {
        let mut state = self.state.lock().unwrap();
        let f = &mut state.follow_through;
        let id = f.pickup.get(agent)?.as_ref()?;
        let offer = f.offers.get(id)?;
        f.covered
            .entry(id.clone())
            .or_default()
            .insert(request.clone());
        f.hidden.insert(id.clone());
        Some(offer.lead.clone())
    }

    pub(crate) fn handling(&self, target: &HandoffTarget) -> bool {
        target.authority.handler == ProjectHandler::Director
            && self
                .state
                .lock()
                .unwrap()
                .follow_through
                .hidden
                .contains(&target.delivery_id)
    }

    /// Do not let an unrelated next run inherit an earlier delivery, even if
    /// it starts before the next pump samples the director's idle status.
    pub(crate) fn settled(&self, agent: &AgentId) {
        let mut state = self.state.lock().unwrap();
        let f = &mut state.follow_through;
        f.pickup.remove(agent);
        f.offers
            .retain(|_, offer| !offer.accepted || &offer.director != agent);
    }
}

impl State {
    /// Sampled under the router guard, after this pump's wait/push selection.
    /// Return only changed projections; never call into publication under it.
    pub(super) fn handoff_changes(
        &mut self,
        d: &Daemon,
        pending: Vec<PendingHandoff>,
        waiting: &HashSet<DeliveryId>,
    ) -> Result<Vec<(PendingHandoff, bool)>> {
        let f = &mut self.follow_through;
        let ids: HashSet<_> = pending.iter().map(|p| &p.target.delivery_id).collect();
        f.offers.retain(|id, _| ids.contains(id));
        f.hidden.retain(|id| ids.contains(id));
        f.covered.retain(|id, _| ids.contains(id));
        let mut changes = Vec::new();
        for item in pending {
            let id = &item.target.delivery_id;
            let authority = &item.target.authority;
            let delegated = !item.private && authority.handler == ProjectHandler::Director;
            let waiting = waiting.contains(id);
            if delegated && waiting {
                f.offers.entry(id.clone()).or_insert_with(|| Offer {
                    director: authority.director_id.clone(),
                    lead: authority.lead_id.clone(),
                    since: Instant::now(),
                    accepted: false,
                    single: false,
                });
            }
            let mut defer = false;
            let mut decision = false;
            if let Some(offer) = f.offers.get(id) {
                let active = if offer.accepted {
                    d.reg.agent(&offer.director)?.is_some_and(|a| {
                        a.lifecycle == Lifecycle::Running
                            && a.stop_intent.is_none()
                            && a.run_status.is_mid_turn()
                    }) && d.rpc_live(&offer.director)?
                } else {
                    waiting || self.reserved.contains(id)
                };
                if delegated && offer.director == authority.director_id && active {
                    defer = offer.accepted || offer.since.elapsed() < OFFER_GRACE;
                    if let Some(requests) = f.covered.get(id) {
                        for request in requests {
                            if matches!(
                                d.reg.request(request)?,
                                Some((_, RequestState::Open | RequestState::Answering))
                            ) {
                                decision = true;
                                break;
                            }
                        }
                    }
                } else {
                    f.offers.remove(id);
                }
            }
            if item.visible {
                let changed = if decision {
                    f.hidden.insert(id.clone())
                } else {
                    f.hidden.remove(id)
                };
                if changed {
                    changes.push((item, false));
                }
            } else if !defer {
                f.hidden.remove(id);
                let alert = !f.covered.contains_key(id);
                changes.push((item, alert));
            }
        }
        Ok(changes)
    }
}

pub(super) fn publish(d: &Daemon, changes: Vec<(PendingHandoff, bool)>) -> Result<()> {
    for (item, alert) in changes {
        let lead = &item.target.authority.lead_id;
        if !item.visible && !d.reg.reveal_handoff(&item.target)? {
            continue;
        }
        if alert {
            d.notifications.owner_handoff(lead);
            d.push.owner_handoff(d, lead);
        }
        d.publish_row(lead);
    }
    Ok(())
}
