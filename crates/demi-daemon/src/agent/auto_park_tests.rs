//! Exercise the actor's deferred parking guards, not just its local predicate.
use super::super::*;
use super::*;
use crate::agent::connected_actor::ConnectedActor;
use crate::daemon::test_support::{FakeDriver, question, record, settle};
use crate::journal::Journal;
use demi_protocol::delivery::{TurnStatus, WaitParams};
use std::future::{Future, poll_fn};
use std::pin::Pin;
use std::task::Poll;
use tokio::io::{AsyncReadExt, DuplexStream};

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
async fn tree_park_rechecks_idle_evidence_and_never_aborts_active_work() {
    let mut w = World::new().await;
    for (idle, status) in [
        (Idle::Confirmed, RunStatus::Thinking),
        (Idle::Unconfirmed, RunStatus::Idle),
        (Idle::AwaitingReceipts, RunStatus::Idle),
    ] {
        w.idle(idle);
        w.actor.status = status;
        let (skip, skipped) = oneshot::channel();
        w.actor
            .command(Cmd::Rpc {
                command: Box::new(Cmd::Stop {
                    mode: StopMode::Park,
                    conversation_generation: None,
                    reply: oneshot::channel().0,
                }),
                require_eligible: true,
                rejected: skip,
            })
            .await;
        assert!(
            matches!(skipped.await, Ok(AdmissionRejection::Skipped(_))),
            "{idle:?} {status:?}"
        );
        w.assert_not_stopping();
        assert!(w.encoded.lock().unwrap().is_empty());
    }
    w.idle(Idle::Confirmed);
    let (reply, receipt) = oneshot::channel();
    let (skip, skipped) = oneshot::channel();
    w.actor
        .command(Cmd::Rpc {
            command: Box::new(Cmd::Stop {
                mode: StopMode::Park,
                conversation_generation: None,
                reply,
            }),
            require_eligible: true,
            rejected: skip,
        })
        .await;
    assert!(skipped.await.is_err());
    assert!(w.encoded.lock().unwrap().is_empty(), "no interrupt/dequeue");
    assert_eq!(w.read_stdin().await, "");
    assert!(w.actor.stopping.as_ref().unwrap().tree_park_reply.is_some());
    let (reply, kill) = oneshot::channel();
    w.actor
        .command(Cmd::Stop {
            mode: StopMode::Kill,
            conversation_generation: None,
            reply,
        })
        .await;

    // Simulate the reaped guard after the owner's separate Kill supersedes
    // the Park. Reap confirms Kill but is not a Parked transition receipt.
    let dir = w.actor.d.cfg.paths.agent_dir(&w.actor.id);
    std::fs::create_dir_all(&dir).unwrap();
    let lock = crate::writer::acquire(&dir).unwrap();
    crate::writer::arm(&lock, &dir, "headless-1").unwrap();
    crate::writer::resolve(&lock, &dir, "headless-1", crate::writer::Proof::Reaped).unwrap();
    drop(lock);
    w.actor.conn.as_mut().unwrap().drop_drains();
    use std::os::unix::process::ExitStatusExt;
    w.actor
        .pipe_event(PipeEvent::Reaped(Ok(std::process::ExitStatus::from_raw(0))))
        .await;
    assert_eq!(kill.await.unwrap(), Ok(()));
    assert!(
        receipt
            .await
            .unwrap()
            .unwrap_err()
            .contains("did not settle as parked")
    );
    assert_eq!(
        w.actor.record().unwrap().lifecycle,
        Lifecycle::Stopped(demi_protocol::agent::StopReason::User)
    );
}

#[tokio::test]
async fn panel_intent_blocks_idle_park_but_not_kill_or_its_writer_proof() {
    let mut w = World::new().await;
    let d = w.actor.d.clone();
    let id = w.actor.id.clone();
    assert!(
        d.reg
            .begin_panel_intent(&id, w.actor.launch, "panel")
            .unwrap()
    );
    w.elapsed();
    w.check().await;
    w.assert_not_stopping();

    let (rejected, rejection) = oneshot::channel();
    w.actor
        .command(Cmd::Rpc {
            command: Box::new(Cmd::Stop {
                mode: StopMode::Park,
                conversation_generation: None,
                reply: oneshot::channel().0,
            }),
            require_eligible: true,
            rejected,
        })
        .await;
    assert_eq!(
        rejection.await.unwrap(),
        AdmissionRejection::Skipped("panel job in progress or outcome unknown")
    );
    w.assert_not_stopping();

    let (reply, mut receipt) = oneshot::channel();
    w.actor
        .command(Cmd::Stop {
            mode: StopMode::Kill,
            conversation_generation: None,
            reply,
        })
        .await;
    assert_eq!(
        w.actor.record().unwrap().stop_intent.unwrap().mode,
        StopMode::Kill
    );
    assert_eq!(w.read_stdin().await, "");
    assert!(matches!(
        receipt.try_recv(),
        Err(oneshot::error::TryRecvError::Empty)
    ));
    assert_eq!(d.reg.panel_intent().unwrap().unwrap().2, "panel");
}

#[tokio::test]
async fn tree_unpark_declines_a_parked_session_with_pending_external_delivery() {
    let mut w = World::new().await;
    w.actor.conn = None;
    w.actor.rpc_live.store(false, Ordering::Relaxed);
    let id = w.actor.id.clone();
    w.actor
        .d
        .reg
        .set_lifecycle(&id, &Lifecycle::Parked { auto: None })
        .unwrap();
    let mut child = record(AgentId("child".into()));
    child.parent_id = Some(id.clone());
    w.actor.d.reg.insert_agent(&child).unwrap();
    settle(
        &w.actor.d.reg,
        &child,
        1,
        TurnStatus::Done,
        "pending result",
    );

    let (skip, skipped) = oneshot::channel();
    w.actor
        .command(Cmd::Rpc {
            command: Box::new(Cmd::Unpark {
                reply: oneshot::channel().0,
            }),
            require_eligible: true,
            rejected: skip,
        })
        .await;
    assert!(
        matches!(skipped.await.unwrap(), AdmissionRejection::Skipped(reason) if reason.contains("pending external delivery"))
    );
    assert!(w.actor.d.reg.has_pending_delivery(&id).unwrap());
    assert!(w.actor.d.reg.queue().unwrap().is_empty());
    assert_eq!(
        w.actor.record().unwrap().lifecycle,
        Lifecycle::Parked { auto: None }
    );
    assert_eq!(w.actor.d.reg.latest_launch(&id).unwrap().unwrap().n, 1);
}

#[tokio::test(start_paused = true)]
async fn scheduled_auto_park_uses_a_fresh_minute_after_actor_restart() {
    fn daemon_at(path: &std::path::Path) -> Arc<Daemon> {
        let mut d = crate::daemon::test_support::daemon(path);
        Arc::get_mut(&mut d).unwrap().cfg.idle_park_minutes = 1;
        assert_eq!(d.cfg.idle_park_after(), Duration::from_secs(60));
        d
    }

    fn connect(d: &Arc<Daemon>, launch: u32) -> (Actor, DuplexStream) {
        let id = AgentId("worker".into());
        if launch == 1 {
            d.reg.insert_agent(&record(id.clone())).unwrap();
        }
        d.reg.set_lifecycle(&id, &Lifecycle::Running).unwrap();
        d.reg.insert_launch(&id, launch).unwrap();
        let journal = d.cfg.paths.state.join(crate::paths::events_log(launch));
        let (stdin, peer) = tokio::io::duplex(64);
        let mut actor = Actor::new(d.clone(), id, Arc::default());
        actor.codec = Some(Box::new(FakeDriver::default()));
        actor.conn = Some(Stdio::new(
            Journal::create(&journal).unwrap(),
            stdin,
            tokio::io::empty(),
            tokio::io::empty(),
        ));
        (actor, peer)
    }

    // Poll the actual select loop to quiescence at each clock step. With
    // no queued command or unscripted I/O, a ready timer cannot lose to a
    // test command used as a barrier. EOF is the stop side-effect witness.
    async fn poll_actor(mut actor: Pin<&mut impl Future<Output = ()>>) {
        poll_fn(|cx| {
            assert!(actor.as_mut().poll(cx).is_pending());
            Poll::Ready(())
        })
        .await;
    }

    fn stop_intent(d: &Daemon) -> Option<crate::registry::StopIntent> {
        d.reg
            .agent(&AgentId("worker".into()))
            .unwrap()
            .unwrap()
            .stop_intent
    }

    async fn assert_parked(d: &Daemon, peer: &mut DuplexStream) {
        let intent = stop_intent(d).expect("scheduled tick persisted park intent");
        assert_eq!(intent.mode, StopMode::Park);
        assert_eq!(intent.auto_park.unwrap().idle_minutes, 1);
        let eof = tokio::time::timeout(Duration::from_millis(1), peer.read(&mut [0u8; 1]))
            .await
            .expect("scheduled park closed the writer's stdin")
            .unwrap();
        assert_eq!(eof, 0);
    }

    let control_dir = tempfile::tempdir().unwrap();
    let control_d = daemon_at(control_dir.path());
    let (control, mut control_peer) = connect(&control_d, 1);
    let (_control_tx, control_rx) = mpsc::unbounded_channel();
    let mut control = Box::pin(control.run(control_rx, mpsc::channel(1).1, Boot::Dormant));
    let restart_dir = tempfile::tempdir().unwrap();
    let old_d = daemon_at(restart_dir.path());
    let (old, _old_peer) = connect(&old_d, 1);
    let (_old_tx, old_rx) = mpsc::unbounded_channel();
    let mut old = Box::pin(old.run(old_rx, mpsc::channel(1).1, Boot::Dormant));
    poll_actor(control.as_mut()).await;
    poll_actor(old.as_mut()).await;
    for _ in 0..3 {
        tokio::time::advance(Duration::from_secs(5)).await;
        poll_actor(control.as_mut()).await;
        poll_actor(old.as_mut()).await;
    }
    assert!(stop_intent(&old_d).is_none());
    drop(old);
    drop(old_d);

    // Reopen the same registry, but create a fresh actor/connection for
    // generation two. The control actor keeps its original clock running.
    let restarted_d = daemon_at(restart_dir.path());
    let (restarted, mut restarted_peer) = connect(&restarted_d, 2);
    let (_restarted_tx, restarted_rx) = mpsc::unbounded_channel();
    let mut restarted = Box::pin(restarted.run(restarted_rx, mpsc::channel(1).1, Boot::Dormant));
    poll_actor(restarted.as_mut()).await;
    for _ in 0..10 {
        tokio::time::advance(Duration::from_secs(5)).await;
        poll_actor(control.as_mut()).await;
        poll_actor(restarted.as_mut()).await;
    }
    // 65s since both original actors started, only 50s since restart.
    assert_parked(&control_d, &mut control_peer).await;
    assert!(
        stop_intent(&restarted_d).is_none(),
        "carried over the old idle baseline"
    );
    tokio::time::advance(Duration::from_secs(9)).await;
    poll_actor(restarted.as_mut()).await;
    assert!(
        stop_intent(&restarted_d).is_none(),
        "parked before a fresh minute"
    );
    // Allow for the normal five-second sampling cadence after the boundary.
    tokio::time::advance(Duration::from_secs(6)).await;
    poll_actor(restarted.as_mut()).await;
    assert_parked(&restarted_d, &mut restarted_peer).await;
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
            ..WaitParams::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(claim.deliveries().len(), 1);
    for idle in [Idle::Confirmed, Idle::Unconfirmed] {
        w.idle(idle);
        w.elapsed();
        w.check().await;
        w.assert_blocked();
        assert!(w.encoded.lock().unwrap().is_empty());
    }
    claim.commit().unwrap();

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
    for table in ["attach_leases", "requests", "result_routes"] {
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
                    .insert("delivery".into(), oneshot::channel().0.into());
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
                        conversation_generation: None,
                        reply: oneshot::channel().0,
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
    w.actor
        .command(Cmd::Stop {
            mode: StopMode::Park,
            conversation_generation: None,
            reply: oneshot::channel().0,
        })
        .await;
    w.elapsed();
    w.check().await;
    assert!(w.actor.idle_since.is_none());
    let intent = w.actor.record().unwrap().stop_intent.unwrap();
    assert!(intent.auto_park.is_none());
}
