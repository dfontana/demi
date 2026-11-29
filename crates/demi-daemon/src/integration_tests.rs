//! Final-feature contracts, against disposable registries.
use super::test_support::{director_record, question, record, scratch_daemon, settle};
use super::*;
use crate::registry::DeliveryState;
use demi_protocol::agent::AutoPark;
use demi_protocol::attach::LeaseState;
use demi_protocol::daemon::StopMode;
use demi_protocol::delivery::TurnStatus;

#[tokio::test]
async fn replacement_name_collision_is_checked_before_stopping_the_current_director() {
    let (_temp, d) = scratch_daemon();
    let director = director_record("Demi".into());
    d.reg.insert_agent(&director).unwrap();
    d.reg.insert_agent(&record("director".into())).unwrap();
    let error = d.new_director().await.unwrap_err();
    assert!(error.contains("already used by agent director"), "{error}");
    assert_eq!(
        d.reg.agent(&director.id).unwrap().unwrap().lifecycle,
        director.lifecycle
    );
    assert_eq!(
        d.reg.agent(&director.id).unwrap().unwrap().role,
        Role::Director
    );
}

#[test]
fn actual_pending_results_and_request_routes_block_idle_park_and_follow_replacement() {
    let (_temp, d) = scratch_daemon();
    let old = director_record("old".into());
    d.reg.insert_agent(&old).unwrap();
    let mut worker = record("worker".into());
    worker.parent_id = Some(old.id.clone());
    worker.spec.parent_id = worker.parent_id.clone();
    d.reg.insert_agent(&worker).unwrap();
    assert!(!d.reg.has_pending_delivery(&old.id).unwrap());
    settle(&d.reg, &worker, 1, TurnStatus::Done, "result");
    assert!(d.reg.has_pending_delivery(&old.id).unwrap());
    assert!(!d.reg.has_pending_delivery(&worker.id).unwrap());
    let deliveries = d.reg.pending_deliveries().unwrap();
    d.reg
        .delivery_state(&[deliveries[0].id.clone()], DeliveryState::Claimed)
        .unwrap();
    assert!(!d.reg.has_pending_delivery(&old.id).unwrap());

    let request = question("question", &worker.id, 1);
    d.reg.open_request(&request, 1).unwrap();
    assert!(
        d.reg.has_pending_delivery(&old.id).unwrap(),
        "real request route blocks even with no result pending"
    );
    // Add another pending result so both kinds of outstanding work move.
    settle(&d.reg, &worker, 2, TurnStatus::Done, "next result");
    let next = director_record("new".into());
    assert_eq!(
        d.reg.replace_director(&old.id, &next, None, None).unwrap(),
        [worker.id.clone()]
    );
    assert!(!d.reg.has_pending_delivery(&old.id).unwrap());
    assert!(d.reg.has_pending_delivery(&next.id).unwrap());
    assert_eq!(
        d.reg.pending_deliveries().unwrap()[0].parent_id.as_ref(),
        Some(&next.id)
    );
    assert_eq!(d.reg.pending_request_routes().unwrap()[0].0, next.id);
    let pending = d.reg.pending_deliveries().unwrap();
    d.reg
        .delivery_state(&[pending[0].id.clone()], DeliveryState::Delivered)
        .unwrap();
    assert!(d.reg.has_pending_delivery(&next.id).unwrap());
    d.reg.mark_request_routes_delivered(&[request.id]).unwrap();
    assert!(!d.reg.has_pending_delivery(&next.id).unwrap());
    assert_eq!(
        d.reg.open_requests(None).unwrap().len(),
        1,
        "route completion must not close owner's inbox"
    );
}

#[test]
fn notification_listener_matches_router_for_stopped_dead_parked_and_attached_parents() {
    let (_temp, d) = scratch_daemon();
    let mut parent = record("parent".into());
    parent.role = Role::Director;
    d.reg.insert_agent(&parent).unwrap();
    assert!(crate::delivery::listening_parent(&d, &parent.id).unwrap());
    d.reg
        .set_lifecycle(
            &parent.id,
            &Lifecycle::Parked {
                auto: Some(AutoPark {
                    idle_minutes: 1,
                    at: now(),
                }),
            },
        )
        .unwrap();
    assert!(crate::delivery::listening_parent(&d, &parent.id).unwrap());
    d.reg
        .set_stop_intent(&parent.id, Some(StopMode::Park))
        .unwrap();
    assert!(!crate::delivery::listening_parent(&d, &parent.id).unwrap());
    d.reg.set_stop_intent(&parent.id, None).unwrap();

    let mut lease = crate::attach::Lease::new(&d.cfg, &parent, false);
    d.reg.save_lease(&parent.id, &lease).unwrap();
    let (bridge, receiver, _) = crate::delivery::bridge(d.clone(), parent.id.clone());
    assert!(
        !crate::delivery::listening_parent(&d, &parent.id).unwrap(),
        "releasing lease cannot accept attached pushes"
    );
    lease.status.state = LeaseState::Attached;
    d.reg.save_lease(&parent.id, &lease).unwrap();
    assert!(crate::delivery::listening_parent(&d, &parent.id).unwrap());
    lease.status.state = LeaseState::Resuming;
    d.reg.save_lease(&parent.id, &lease).unwrap();
    assert!(!crate::delivery::listening_parent(&d, &parent.id).unwrap());
    lease.status.state = LeaseState::Attached;
    d.reg.save_lease(&parent.id, &lease).unwrap();
    drop(receiver);
    assert!(
        !crate::delivery::listening_parent(&d, &parent.id).unwrap(),
        "closed bridge receiver is not a listener"
    );
    drop(bridge);
}
