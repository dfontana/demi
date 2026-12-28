//! An unanswered native question can outlive its parent route. Track only
//! live request identities, not their content, and never claim a delivery.

use std::collections::{HashSet, hash_map::Entry};
use std::time::{Duration, Instant};

use demi_protocol::ids::AgentId;
use demi_protocol::interaction::InteractionRequest;

use super::{Alert, NotificationService};
use crate::daemon::Daemon;
use crate::registry::{AgentRecord, RequestState};

const OFFER_GRACE: Duration = Duration::from_secs(2);

#[derive(Clone)]
pub(super) enum Question {
    Deferred { parent: AgentId, since: Instant },
    Offered,
}

fn can_route(daemon: &Daemon, parent: &AgentId, request: &InteractionRequest) -> bool {
    // The router's actual branch and privacy checks include same-branch
    // parents during Take and protected work after Hand back. Do not retain
    // any permit while publishing or waiting for an answer.
    crate::delivery::listening_parent(daemon, parent).unwrap_or(false)
        && daemon
            .reg
            .coordination
            .admit_delivery(
                &daemon.reg,
                Some(parent),
                &request.agent_id,
                None,
                Some(&request.id),
                true,
            )
            .is_ok()
}

impl NotificationService {
    pub(super) fn question_opened(&self, daemon: &Daemon, request: &InteractionRequest) {
        if !self.inner.settings.desktop && daemon.cfg.ntfy.is_none() {
            return;
        }
        // The registry retains first-answer state on a duplicate native open.
        if !matches!(
            daemon.reg.request(&request.id),
            Ok(Some((_, RequestState::Open)))
        ) {
            return;
        }
        let Ok(Some(record)) = daemon.reg.agent(&request.agent_id) else {
            return;
        };
        let parent = record
            .parent_id
            .as_ref()
            .filter(|p| can_route(daemon, p, request));
        let now = Instant::now();
        {
            let mut state = self.inner.state.lock().unwrap();
            let Entry::Vacant(entry) = state.questions.entry(request.id.clone()) else {
                return;
            };
            if let Some(parent) = parent {
                entry.insert(Question::Deferred {
                    parent: parent.clone(),
                    since: now,
                });
                return;
            }
            entry.insert(Question::Offered);
        }
        self.offer_question(daemon, &record);
    }

    fn offer_question(&self, daemon: &Daemon, record: &AgentRecord) {
        let alert = if record.parent_id.is_some() {
            Alert::ProjectRequest
        } else {
            Alert::Request
        };
        self.send(&record.id, &record.name, alert, Instant::now());
        if !record.is_root_director() {
            // Roots already have a replay-aware ntfy path.
            daemon.push.owner_question(daemon);
        }
    }

    pub(crate) fn check_questions(&self, daemon: &Daemon) {
        self.recheck(daemon, None);
    }

    /// A new unrelated run must not inherit an earlier receipt just because
    /// the periodic check missed the parent's idle transition.
    pub(crate) fn parent_settled(&self, daemon: &Daemon, parent: &AgentId) {
        self.recheck(daemon, Some(parent));
    }

    fn recheck(&self, daemon: &Daemon, settled: Option<&AgentId>) {
        // Never hold the listener lock across registry or router calls.
        let questions: Vec<_> = self
            .inner
            .state
            .lock()
            .unwrap()
            .questions
            .iter()
            .filter(|(_, q)| {
                settled
                    .is_none_or(|id| matches!(q, Question::Deferred { parent, .. } if parent == id))
            })
            .map(|(id, q)| (id.clone(), q.clone()))
            .collect();
        if questions.is_empty() {
            return;
        }
        let mut pending = HashSet::new();
        if questions
            .iter()
            .any(|(_, q)| matches!(q, Question::Deferred { .. }))
        {
            let Ok(routes) = daemon.reg.pending_request_routes() else {
                return;
            };
            pending.extend(routes.into_iter().map(|(_, r)| r.request.id));
        }
        for (id, question) in questions {
            let Ok(request) = daemon.reg.request(&id) else {
                continue;
            };
            let request = match request {
                Some((request, RequestState::Open)) => request,
                Some((_, RequestState::Answering)) => continue,
                _ => {
                    self.inner.state.lock().unwrap().questions.remove(&id);
                    continue;
                }
            };
            let Question::Deferred { parent, since } = question else {
                continue;
            };
            // A pending push is not proof that anyone is working on it.
            // Only a receipt plus active follow-through extends the grace.
            let handling = if pending.contains(&id) {
                since.elapsed() < OFFER_GRACE
            } else {
                settled.is_none()
                    && daemon
                        .reg
                        .agent(&parent)
                        .is_ok_and(|a| a.is_some_and(|a| a.run_status.is_mid_turn()))
            };
            if handling && can_route(daemon, &parent, &request) {
                continue;
            }
            let Ok(Some(record)) = daemon.reg.agent(&request.agent_id) else {
                continue;
            };
            {
                let mut state = self.inner.state.lock().unwrap();
                let Some(q @ Question::Deferred { .. }) = state.questions.get_mut(&id) else {
                    continue;
                };
                *q = Question::Offered;
            }
            self.offer_question(daemon, &record);
        }
    }
}
