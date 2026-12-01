use super::*;
use crate::daemon::test_support::{daemon, scratch_daemon};

fn target(d: &Arc<Daemon>, id: &str, launch: u32) -> (Registration, mpsc::Receiver<Query>) {
    Hub::register(d, &AgentId(id.into()), Some(launch)).unwrap()
}
fn applying(t: &Target, job: &str) -> (Query, oneshot::Receiver<PanelReply>) {
    let (reply, rx) = oneshot::channel();
    (
        Query::new(
            wire(
                t,
                PanelOp::Apply {
                    instance: "i".into(),
                    plan: "p".into(),
                },
                Some(job.into()),
            ),
            reply,
            Some({
                let life = Life::default();
                assert!(life.bind(&t.agent, "i"));
                Ticket {
                    life,
                    binding: (t.agent.clone(), "i".into()),
                }
            }),
        ),
        rx,
    )
}

#[test]
fn overflowing_panel_catalogue_is_refused_without_partial_or_evicted_reservations() {
    let mut known: BTreeSet<_> = (0..MAX_ROUTES - 1).map(|i| format!("old-{i}")).collect();
    let before = known.clone();
    let offers = [("first".into(), "a".into()), ("second".into(), "b".into())];
    assert_eq!(
        Owner::remember(&mut known, &offers),
        Err(PanelRefusal::Busy)
    );
    assert_eq!(known, before);
    assert!(Owner::remember(&mut known, &offers[..1]).is_ok());
    assert!(
        Owner::remember(&mut known, &offers[..1]).is_ok(),
        "same live route is still available at capacity"
    );
}

#[test]
fn only_a_current_matching_headless_writer_with_an_available_panel_lane_admits_apply() {
    let (_dir, d) = scratch_daemon();
    let (old, _) = target(&d, "a", 2);
    let (active, mut inbox) = target(&d, "a", 2);
    for (t, launch, live, panel_available, reason) in [
        (&old.target, 2, true, true, PanelRefusal::Unavailable),
        (&active.target, 1, true, true, PanelRefusal::Unavailable),
        (&active.target, 2, false, true, PanelRefusal::Unavailable),
        (&active.target, 2, true, false, PanelRefusal::Busy),
    ] {
        let (q, mut reply) = applying(t, "testjob");
        dispatch(&d, t.clone(), q, launch, live, panel_available);
        assert_eq!(reply.try_recv().unwrap(), refused(reason));
        assert!(d.reg.panel_intent().unwrap().is_none());
    }
    // Both stages of a new action still respect the panel's own busy fence.
    let (tx, mut prepared) = oneshot::channel();
    let prepare = PanelOp::Prepare {
        instance: "i".into(),
        rev: 1,
        action_ref: "x".into(),
    };
    let q = Query::new(wire(&active.target, prepare, None), tx, None);
    dispatch(&d, active.target.clone(), q, 2, true, false);
    assert_eq!(prepared.try_recv().unwrap(), refused(PanelRefusal::Busy));
    assert!(inbox.try_recv().is_err());
    drop(old);
    let (q, reply) = applying(&active.target, "kept");
    dispatch(&d, active.target.clone(), q, 2, true, true);
    let mut q = inbox.try_recv().unwrap();
    assert_eq!(q.wire.job.as_deref(), Some("kept"));
    assert!(
        q.fence
            .as_mut()
            .unwrap()
            .try_first(true, || Ok(1))
            .unwrap()
            .is_ok()
    );
    drop(reply);
    drop(q);
    drop(active);
    assert!(
        fenced(&d, &AgentId("a".into())).unwrap(),
        "lost response is not settlement"
    );
    let (other, _inbox) = target(&d, "b", 2);
    assert!(
        begin(&d, &other.target, "new").is_err(),
        "cross-session shared resource fence"
    );
}

#[test]
fn unforwarded_apply_is_revoked_at_first_byte_after_close_eof_or_bridge_replacement() {
    let (_dir, d) = scratch_daemon();
    for case in [
        "close",
        "eof",
        "abandoned-queue",
        "kill-before-write",
        "replaced",
        "stale-settle",
    ] {
        let (reg, mut bridge_queue) = target(&d, "a", 1);
        let (q, _rx) = applying(&reg.target, "job");
        let life = q.ticket.as_ref().unwrap().life.clone();
        dispatch(&d, reg.target.clone(), q, 1, true, true);
        assert!(fenced(&d, &reg.target.agent).unwrap());
        if case == "abandoned-queue" {
            drop(bridge_queue);
            assert!(!fenced(&d, &reg.target.agent).unwrap());
            continue;
        }
        let mut q = bridge_queue.try_recv().unwrap();
        let fence = q.fence.as_mut().unwrap();
        if case == "stale-settle" {
            assert_eq!(fence.try_first(true, || Ok(1)).unwrap().unwrap(), 1);
        }
        let _replacement = match case {
            "kill-before-write" => {
                d.panels.revoke(&reg.target.agent, reg.target.launch);
                None
            }
            "eof" => {
                life.disconnect();
                None
            }
            "close" => {
                assert!(!life.close(&reg.target.agent, "other"));
                assert!(life.close(&reg.target.agent, "i"));
                None
            }
            _ => Some(target(&d, "a", 1)),
        };
        if case == "stale-settle" {
            assert!(settle(&d, &reg.target, "job").is_err());
            assert!(fenced(&d, &reg.target.agent).unwrap());
            break;
        }
        assert!(
            fence
                .try_first(true, || panic!("revoked apply written"))
                .is_none()
        );
        drop(q);
        assert!(!fenced(&d, &reg.target.agent).unwrap());
    }
}

#[test]
fn shutdown_before_first_byte_vetoes_even_previously_sampled_rpc_liveness() {
    let (_dir, d) = scratch_daemon();
    let (reg, mut bridge_queue) = target(&d, "a", 1);
    let (q, _rx) = applying(&reg.target, "job");
    dispatch(&d, reg.target.clone(), q, 1, true, true);
    let mut q = bridge_queue.try_recv().unwrap();
    d.begin_shutdown();
    assert!(
        q.fence
            .as_mut()
            .unwrap()
            .try_first(true, || panic!("shutdown apply written"))
            .is_none()
    );
    drop(q);
    assert!(!fenced(&d, &reg.target.agent).unwrap());
}

#[test]
fn restart_never_replays_and_requires_exact_writer_proof() {
    let (dir, d) = scratch_daemon();
    let (a, _rx) = target(&d, "a", 3);
    begin(&d, &a.target, "opaque").unwrap();
    drop(a);
    drop(d);
    let d = daemon(dir.path());
    let (b, _rx) = target(&d, "b", 1);
    assert!(begin(&d, &b.target, "tooearly").is_err());
    assert!(repairable(&d, &AgentId("a".into()), 3));
    assert!(!repairable(&d, &AgentId("a".into()), 2));
    assert!(!repairable(&d, &AgentId("b".into()), 3));
    let path = d.cfg.paths.agent_dir(&AgentId("a".into()));
    std::fs::create_dir_all(&path).unwrap();
    let lock = writer::acquire(&path).unwrap();
    for launch in [2, 3] {
        let generation = format!("headless-{launch}");
        writer::arm(&lock, &path, &generation).unwrap();
        writer::resolve(&lock, &path, &generation, writer::Proof::Reaped).unwrap();
        assert_eq!(fenced(&d, &AgentId("a".into())).unwrap(), launch == 2);
    }
    begin(&d, &b.target, "fresh").unwrap();
    assert!(finish(&d, &b.target, "opaque").is_err());
    assert!(fenced(&d, &b.target.agent).unwrap());
    finish(&d, &b.target, "fresh").unwrap();
}

#[tokio::test]
async fn unavailable_catalogue_is_empty_without_creating_an_actor() {
    let (_dir, d) = scratch_daemon();
    let agent = AgentId("parked".into());
    let mut owner = Owner::default();
    let r = owner
        .call(
            &d,
            PanelCall {
                agent_id: agent.clone(),
                op: PanelOp::Catalog,
            },
        )
        .await;
    assert!(matches!(r,PanelReply::Catalog{routes} if routes.is_empty()));
    assert!(d.existing_handle(&agent).is_none());
    let result = Owner::default()
        .call(
            &d,
            PanelCall {
                agent_id: agent.clone(),
                op: PanelOp::Apply {
                    instance: "foreign".into(),
                    plan: "p".into(),
                },
            },
        )
        .await;
    assert_eq!(result, refused(PanelRefusal::Stale));
    assert!(d.existing_handle(&agent).is_none());
}
