use super::*;
use crate::agent::Handle;
use crate::daemon::test_support::{
    director_record, install_handle, question, record, scratch_daemon,
};
use crate::delivery::{bridge, pump, tests::attach_parent, wait};
use crate::registry::AgentRecord;
use demi_adapters::driver::{ReportWitness, Settlement};
use demi_protocol::agent::{ReportOutcome, RunStatus};
use demi_protocol::delivery::{TurnStatus, WaitParams};
use demi_protocol::ids::Timestamp;
use demi_protocol::interaction::CloseOutcome;
use std::sync::Arc;

fn blocked(d: &Daemon, root: &AgentRecord, name: &str) -> HandoffTarget {
    let mut lead = record(name.into());
    lead.parent_id = Some(root.id.clone());
    lead.spec.parent_id = lead.parent_id.clone();
    lead.lifecycle = Lifecycle::Running;
    d.reg.insert_agent(&lead).unwrap();
    d.reg.insert_launch(&lead.id, 1).unwrap();
    d.reg
        .settle(
            &lead,
            1,
            1,
            Timestamp(1),
            Settlement {
                report: Some(ReportWitness {
                    authority: d.reg.authority(&lead.id).unwrap().unwrap(),
                    outcome: ReportOutcome::Blocked,
                }),
                source_message_id: Some("message".into()),
                text: "Outcome: blocked\nNeed an export".into(),
                status: TurnStatus::Done,
                error: None,
                usage: None,
            },
            None,
        )
        .unwrap();
    d.reg
        .pending_handoffs()
        .unwrap()
        .into_iter()
        .find(|h| h.target.authority.lead_id == lead.id)
        .unwrap()
        .target
}

fn busy(d: &Daemon) -> AgentRecord {
    let mut root = director_record("root".into());
    root.lifecycle = Lifecycle::Running;
    root.run_status = RunStatus::Thinking;
    d.reg.insert_agent(&root).unwrap();
    install_handle(d, root.id.clone(), Handle::stub_live_writer().0);
    root
}

async fn pickup(d: &Arc<Daemon>, target: &HandoffTarget) {
    let claim = wait(
        d.clone(),
        Some(target.authority.director_id.clone()),
        WaitParams {
            ids: Some(vec![target.authority.lead_id.clone()]),
            timeout_ms: Some(0),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(claim.deliveries()[0].id, target.delivery_id);
    claim.commit().unwrap();
}

#[tokio::test(start_paused = true)]
async fn unresponsive_bridge_offer_expires_without_claiming_the_result() {
    let (_temp, d) = scratch_daemon();
    let root = busy(&d);
    attach_parent(&d, &root);
    let (_registration, mut rx, _) = bridge(d.clone(), root.id.clone());
    let target = blocked(&d, &root, "lead");
    let visible = || {
        d.reg
            .blocked_handoff(&target.authority.lead_id)
            .unwrap()
            .is_some()
    };
    pump(&d).unwrap();
    let unacknowledged = rx.try_recv().unwrap();
    assert!(!visible());
    tokio::time::advance(OFFER_GRACE).await;
    pump(&d).unwrap();
    assert!(visible());
    assert_eq!(
        d.reg.pending_deliveries().unwrap()[0].id,
        target.delivery_id
    );
    drop(unacknowledged);
    pump(&d).unwrap();
    assert!(visible());
}

#[tokio::test]
async fn two_separate_waits_or_an_older_question_are_not_a_unique_decision() {
    let (_temp, d) = scratch_daemon();
    let root = busy(&d);
    let a = blocked(&d, &root, "A");
    let b = blocked(&d, &root, "B");
    for target in [&a, &b] {
        assert!(d.reg.reveal_handoff(target).unwrap());
    }
    let before = question("before", &root.id, 1);
    d.reg.open_request(&before, 1).unwrap();
    assert!(d.deliveries.native_decision(&root.id, &before.id).is_none());
    pickup(&d, &a).await;
    // Keep B out of the router until the second wait. This check must not
    // hide A just because the director already had an open question.
    assert!(!d.deliveries.handling(&a));
    pickup(&d, &b).await;
    let after = question("after", &root.id, 2);
    d.reg.open_request(&after, 1).unwrap();
    assert!(d.deliveries.native_decision(&root.id, &after.id).is_none());
    pump(&d).unwrap();
    assert!(!d.deliveries.handling(&a));
    assert!(!d.deliveries.handling(&b));
}

#[tokio::test]
async fn idle_claim_does_not_give_an_unrelated_run_the_blocker() {
    let (_temp, d) = scratch_daemon();
    let root = busy(&d);
    d.reg.set_status(&root.id, RunStatus::Idle).unwrap();
    let target = blocked(&d, &root, "A");
    pickup(&d, &target).await;
    // The next pump can first observe the director busy again. Receipt
    // outside an active run is not evidence this new run is following up.
    d.reg.set_status(&root.id, RunStatus::Thinking).unwrap();
    let question = question("unrelated", &root.id, 1);
    d.reg.open_request(&question, 1).unwrap();
    assert!(
        d.deliveries
            .native_decision(&root.id, &question.id)
            .is_none()
    );
    pump(&d).unwrap();
    assert!(d.reg.pending_handoffs().unwrap()[0].visible);
}

#[tokio::test(start_paused = true)]
async fn registered_wait_has_first_chance_and_all_related_decisions_must_close() {
    let (_temp, d) = scratch_daemon();
    let root = busy(&d);
    let claim = tokio::spawn(wait(
        d.clone(),
        Some(root.id.clone()),
        WaitParams {
            timeout_ms: Some(10_000),
            ..Default::default()
        },
    ));
    tokio::task::yield_now().await;
    assert!(d.deliveries.waiting(&root.id));
    let target = blocked(&d, &root, "A");
    pump(&d).unwrap();
    assert!(!d.reg.pending_handoffs().unwrap()[0].visible);
    claim.await.unwrap().unwrap().commit().unwrap();
    tokio::time::advance(OFFER_GRACE).await;
    pump(&d).unwrap();
    assert!(!d.reg.pending_handoffs().unwrap()[0].visible);
    // A late pickup of an already-visible candidate uses the same receipt.
    assert!(d.reg.reveal_handoff(&target).unwrap());
    let first = question("first", &root.id, 1);
    let second = question("second", &root.id, 2);
    for request in [&first, &second] {
        assert!(d.reg.open_request(request, 1).unwrap());
        assert_eq!(
            d.deliveries.native_decision(&root.id, &request.id),
            Some(target.authority.lead_id.clone())
        );
    }
    assert!(d.deliveries.handling(&target));
    for request in [&second, &first] {
        d.reg
            .close_request(&request.id, CloseOutcome::Cancelled)
            .unwrap();
        pump(&d).unwrap();
        assert_eq!(d.deliveries.handling(&target), request.id == second.id);
    }
}
