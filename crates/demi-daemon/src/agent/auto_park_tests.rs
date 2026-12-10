//! Exercise the actor's deferred parking guards, not just its local predicate.
use super::super::*;
use super::*;
use crate::agent::connected_actor::ConnectedActor;
use crate::daemon::test_support::{FakeDriver, question, record, settle};
use crate::registry::DeliveryState;
use demi_protocol::delivery::{TurnStatus, WaitParams};

struct World {
    base: ConnectedActor,
    tx: mpsc::UnboundedSender<Cmd>,
    commands: mpsc::UnboundedReceiver<Cmd>,
}

impl World {
    async fn new() -> Self {
        let (tx, commands) = mpsc::unbounded_channel();
        Self {
            base: ConnectedActor::new("parent"),
            tx,
            commands,
        }
    }

    fn elapsed(&mut self) {
        self.actor.idle_since =
            Some(Instant::now() - self.actor.d.cfg.idle_park_after() - Duration::from_secs(1));
    }

    fn idle(&mut self, idle: Idle) {
        self.actor.codec = Some(Box::new(FakeDriver {
            idle,
            encoded: self.encoded.clone(),
            ..FakeDriver::default()
        }));
    }

    async fn check(&mut self) {
        self.base.actor.auto_park_check(&self.commands).await;
    }

    fn assert_blocked(&self) {
        assert!(self.actor.idle_since.is_none());
        self.assert_not_stopping();
    }

    fn assert_not_stopping(&self) {
        assert!(self.actor.stopping.is_none());
        assert!(self.actor.record().unwrap().stop_intent.is_none());
    }
}

impl std::ops::Deref for World {
    type Target = ConnectedActor;
    fn deref(&self) -> &ConnectedActor {
        &self.base
    }
}

impl std::ops::DerefMut for World {
    fn deref_mut(&mut self) -> &mut ConnectedActor {
        &mut self.base
    }
}

#[tokio::test]
async fn actor_waits_for_reserved_results_and_pending_request_routes_before_parking() {
    let mut w = World::new().await;
    let mut child = record(AgentId("child".into()));
    child.parent_id = Some(w.actor.id.clone());
    w.actor.d.reg.insert_agent(&child).unwrap();
    settle(&w.actor.d.reg, &child, 1, TurnStatus::Done, "result");
    let claim = crate::delivery::wait(
        w.actor.d.clone(),
        None,
        WaitParams {
            ids: Some(vec![child.id.clone()]),
            timeout_ms: Some(0),
        },
    )
    .await
    .unwrap();
    assert_eq!(claim.deliveries.len(), 1);
    for idle in [Idle::Confirmed, Idle::Unconfirmed] {
        w.idle(idle);
        w.elapsed();
        w.check().await;
        w.assert_blocked();
        assert!(w.encoded.lock().unwrap().is_empty());
    }
    claim.commit(DeliveryState::Claimed).unwrap();
    drop(claim);

    let request = question("question", &child.id, 1);
    w.actor.d.reg.open_request(&request, 1).unwrap();
    for idle in [Idle::Confirmed, Idle::Unconfirmed] {
        w.idle(idle);
        w.elapsed();
        w.check().await;
        w.assert_blocked();
        assert!(w.encoded.lock().unwrap().is_empty());
    }
    w.actor
        .d
        .reg
        .mark_request_routes_delivered(&[request.id])
        .unwrap();

    // Clearing either blocker cannot inherit the elapsed baseline. Only a
    // fresh continuous interval can persist intent and close the harness.
    w.idle(Idle::Confirmed);
    w.check().await;
    assert!(w.actor.idle_since.is_some());
    w.assert_not_stopping();
    w.elapsed();
    w.check().await;
    let intent = w.actor.record().unwrap().stop_intent.unwrap();
    assert_eq!(intent.mode, StopMode::Park);
    assert_eq!(intent.auto_park.unwrap().idle_minutes, 20);
    let stopping = w.actor.stopping.as_ref().unwrap();
    assert!(stopping.replies.is_empty());
    assert_eq!(w.read_stdin().await, "", "stdin closed after parking");
}

#[tokio::test]
async fn actor_requires_confirmed_idle_and_only_probes_when_receipts_allow_it() {
    let mut w = World::new().await;
    w.idle(Idle::AwaitingReceipts);
    w.elapsed();
    w.check().await;
    w.assert_blocked();
    assert!(!w.actor.checking_idle);
    assert!(w.encoded.lock().unwrap().is_empty());

    w.idle(Idle::Unconfirmed);
    w.elapsed();
    w.check().await;
    w.assert_blocked();
    assert!(w.actor.checking_idle);
    assert_eq!(*w.encoded.lock().unwrap(), [HarnessCommand::GetState]);
    assert_eq!(w.stdin_write().await, "line-0\n");
    w.check().await;
    w.assert_blocked();
    assert_eq!(w.encoded.lock().unwrap().len(), 1);

    // The normalized probe response makes confirmation fresh, but starts
    // a new interval rather than preserving the baseline from before it.
    w.actor.checking_idle = false;
    w.idle(Idle::Confirmed);
    w.check().await;
    assert!(w.actor.idle_since.is_some());
    w.assert_not_stopping();
}

#[tokio::test]
async fn actor_fails_closed_when_parking_registry_checks_fail() {
    for table in ["attach_leases", "requests", "deliveries"] {
        let mut w = World::new().await;
        // A corrupt/unavailable store must not turn an old baseline into a
        // park. The separate connection touches only this temporary registry.
        rusqlite::Connection::open(w.actor.d.cfg.paths.db())
            .unwrap()
            .execute(&format!("DROP TABLE {table}"), [])
            .unwrap();
        for idle in [Idle::Confirmed, Idle::Unconfirmed] {
            w.idle(idle);
            w.elapsed();
            w.check().await;
            w.assert_blocked();
            assert!(w.encoded.lock().unwrap().is_empty(), "{table}");
            assert!(!w.actor.checking_idle, "{table}");
        }
    }
}

#[tokio::test]
async fn actor_blockers_reset_confirmed_idle() {
    for blocker in [
        "no connection",
        "not running",
        "not idle",
        "codec busy",
        "codec request",
        "input",
        "delivery",
        "request",
        "active lease",
        "stored lease",
        "queued command",
    ] {
        let mut w = World::new().await;
        match blocker {
            "no connection" => w.actor.conn = None,
            "not running" => w
                .actor
                .d
                .reg
                .set_lifecycle(&w.actor.id, &Lifecycle::Parked { auto: None })
                .unwrap(),
            "not idle" => w.actor.status = RunStatus::Thinking,
            "codec busy" | "codec request" => {
                w.actor.codec = Some(Box::new(FakeDriver {
                    busy: blocker == "codec busy",
                    open_requests: blocker == "codec request",
                    encoded: w.encoded.clone(),
                    ..FakeDriver::default()
                }));
            }
            "input" => w.actor.awaiting_input = true,
            "delivery" => {
                w.actor
                    .receipts
                    .delivery
                    .insert("delivery".into(), oneshot::channel().0);
            }
            "request" => {
                let request = question("question", &w.actor.id, 1);
                w.actor.d.reg.open_request(&request, 1).unwrap();
            }
            "active lease" | "stored lease" => {
                let lease = Lease::new(&w.actor.d.cfg, &w.actor.record().unwrap(), false);
                if blocker == "active lease" {
                    w.actor.attach.lease = Some(lease);
                } else {
                    w.actor.d.reg.save_lease(&w.actor.id, &lease).unwrap();
                }
            }
            "queued command" => {
                assert!(
                    w.tx.send(Cmd::Interrupt {
                        reply: oneshot::channel().0
                    })
                    .is_ok()
                );
            }
            _ => unreachable!(),
        }
        w.elapsed();
        w.check().await;
        w.assert_blocked();
        assert!(w.encoded.lock().unwrap().is_empty(), "{blocker}");
    }
}

#[tokio::test]
async fn actor_does_not_auto_park_over_a_manual_stop() {
    let mut w = World::new().await;
    w.actor.stop(StopMode::Park, None, None).await;
    w.elapsed();
    w.check().await;
    assert!(w.actor.idle_since.is_none());
    let intent = w.actor.record().unwrap().stop_intent.unwrap();
    assert!(intent.auto_park.is_none());
}
