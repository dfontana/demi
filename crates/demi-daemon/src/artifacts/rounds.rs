//! Live-only correlation between the writer journal and the separate bridge
//! socket. Neither a browser receipt, an RPC parameter, nor text is a grant.

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::time::Duration;

use demi_adapters::driver::ReviewWitness;
use demi_protocol::artifact::ArtifactPublication;
use demi_protocol::ids::AgentId;
use tokio::sync::Notify;

use super::store::PublishIntent;

#[derive(Default)]
struct Turn {
    revision: Option<ArtifactPublication>,
    executions: HashSet<String>,
}

#[derive(Default)]
pub(super) struct Rounds {
    live: Mutex<HashMap<AgentId, Turn>>,
    observed: Notify,
}

impl Rounds {
    /// Only the live actor calls this, in journal order. Pending requests
    /// belong to that writer, keyed by the *encoded* prompt's exact RPC id.
    pub(super) fn observe(
        &self,
        agent: &AgentId,
        pending: &mut HashMap<String, ArtifactPublication>,
        witness: ReviewWitness,
    ) {
        let mut live = self.live.lock().unwrap();
        match witness {
            ReviewWitness::Input(id) => {
                live.remove(agent);
                if let Some(target) = id.and_then(|id| pending.remove(&id)) {
                    live.entry(agent.clone()).or_default().revision = Some(target);
                }
            }
            ReviewWitness::Boundary => {
                live.remove(agent);
            }
            ReviewWitness::Executing(id) => {
                let turn = live.entry(agent.clone()).or_default();
                // Markers normally bracket one call. Do not accumulate an
                // unbounded number if a writer never closes its invocations.
                if turn.executions.len() < 128 {
                    turn.executions.insert(id);
                    self.observed.notify_waiters();
                }
            }
            ReviewWitness::Finished(id) => {
                if let Some(turn) = live.get_mut(agent) {
                    turn.executions.remove(&id);
                }
            }
        }
    }

    /// Pi emits the private marker before the bridge issues the RPC, but
    /// these use different pipes. Bound the wait for reordered I/O. A
    /// timeout cannot grant anything; always recheck at publication.
    pub(super) async fn rendezvous(&self, agent: &AgentId, execution: &str) {
        let _ = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let notified = self.observed.notified();
                if self
                    .live
                    .lock()
                    .unwrap()
                    .get(agent)
                    .is_some_and(|turn| turn.executions.contains(execution))
                {
                    return;
                }
                notified.await;
            }
        })
        .await;
    }

    /// Sample only inside the artifact mutation gate, after import. A later
    /// turn cannot substitute its execution, and the store's edition CAS
    /// spends the request only if a changed bundle actually commits.
    pub(super) fn intent(&self, agent: &AgentId, execution: Option<&str>) -> PublishIntent {
        // Legacy and attached bridges still support first publication, never
        // a revision. A marked invocation must remain live during import:
        // if it expires, it can't silently downgrade to a brand new link.
        let Some(execution) = execution else {
            return PublishIntent::New;
        };
        let live = self.live.lock().unwrap();
        let Some(turn) = live
            .get(agent)
            .filter(|turn| turn.executions.contains(execution))
        else {
            return PublishIntent::RetryOnly;
        };
        turn.revision
            .clone()
            .map_or(PublishIntent::New, PublishIntent::Revise)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ReviewWitness::*;

    #[tokio::test]
    async fn only_this_live_invocation_after_exact_consumption_can_revise() {
        let rounds = Rounds::default();
        let agent = AgentId("alice".into());
        let target = ArtifactPublication {
            instance: "edition-id".into(),
            edition: 7,
        };
        let mut requests = HashMap::from([("prompt".into(), target.clone())]);
        let mut emit = |w| rounds.observe(&agent, &mut requests, w);
        use PublishIntent::*;
        let intent = |id| rounds.intent(&agent, Some(id));
        emit(Executing("too-early".into()));
        assert_eq!(intent("too-early"), New);
        emit(Input(Some("wrong".into())));
        emit(Executing("other".into()));
        assert_eq!(intent("other"), New);
        emit(Input(Some("prompt".into())));
        assert_eq!(intent("too-early"), RetryOnly);
        assert_eq!(intent("other"), RetryOnly);
        assert_eq!(rounds.intent(&agent, None), New);
        assert_eq!(intent("raw"), RetryOnly);
        tokio::join!(rounds.rendezvous(&agent, "real"), async {
            tokio::task::yield_now().await;
            emit(Executing("real".into()));
        });
        assert_eq!(intent("real"), Revise(target.clone()));
        assert_eq!(
            rounds.intent(&AgentId("bob".into()), Some("real")),
            RetryOnly
        );
        emit(Finished("real".into()));
        assert_eq!(intent("real"), RetryOnly);
        emit(Executing("retry".into()));
        assert_eq!(intent("retry"), Revise(target));
        emit(Boundary);
        assert_eq!(intent("retry"), RetryOnly);
        emit(Input(Some("prompt".into())));
        emit(Executing("later".into()));
        assert_eq!(intent("later"), New);
    }
}
