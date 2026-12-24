use super::tests::{attach_parent, durable_delivery_state, pump_once};
use super::*;
use crate::daemon::test_support::{director_record, question, record, scratch_daemon, settle};
use crate::registry::{AgentRecord, Transfer};
use demi_protocol::authority::{
    HandbackQuietParams, ProjectHandler, TakeParams, TransferDisposition,
};

fn child(d: &Daemon, id: &str, parent: &AgentRecord) -> AgentRecord {
    let mut child = record(id.into());
    child.parent_id = Some(parent.id.clone());
    child.spec.parent_id = child.parent_id.clone();
    child.depth = parent.depth + 1;
    d.reg.insert_agent(&child).unwrap();
    child
}

fn complete_test_lease(d: &Daemon, id: &AgentId) {
    let mut lease = d.reg.lease(id).unwrap().unwrap();
    lease.status.state = LeaseState::Completed;
    d.reg.save_lease(id, &lease).unwrap();
    d.reg
        .set_lifecycle(id, &demi_protocol::agent::Lifecycle::Parked { auto: None })
        .unwrap();
}

async fn held_branch(
    d: &Arc<Daemon>,
) -> (AgentRecord, AgentRecord, AgentRecord, HandbackQuietParams) {
    let root = director_record("director".into());
    d.reg.insert_agent(&root).unwrap();
    let lead = child(d, "lead", &root);
    let worker = child(d, "worker", &lead);
    let take = TakeParams {
        lead_id: lead.id.clone(),
        director_id: root.id.clone(),
        expected_revision: 0,
        operation_id: "take".into(),
        expected_open_request_id: None,
    };
    let receipt = d
        .reg
        .coordination
        .transfer(d, Transfer::TakeQuiet(&take))
        .await
        .unwrap();
    assert_eq!(receipt.disposition, TransferDisposition::Applied);
    let handback = HandbackQuietParams {
        lead_id: lead.id.clone(),
        director_id: root.id.clone(),
        expected_revision: 1,
        operation_id: "hand-back".into(),
    };
    (root, lead, worker, handback)
}

async fn poll_wait(d: &Arc<Daemon>, caller: Option<&AgentId>, id: &AgentId) -> WaitClaim {
    wait(
        d.clone(),
        caller.cloned(),
        WaitParams {
            ids: Some(vec![id.clone()]),
            timeout_ms: Some(0),
            ..WaitParams::default()
        },
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn buffered_private_wait_claim_fences_only_its_branch_through_cancellation() {
    let (_temp, d) = scratch_daemon();
    let (root, lead, worker, handback) = held_branch(&d).await;
    let other = child(&d, "other-lead", &root);
    settle(
        &d.reg,
        &worker,
        1,
        TurnStatus::Done,
        "reserved while private",
    );
    let buffered = poll_wait(&d, Some(&lead.id), &worker.id).await;
    assert_eq!(buffered.deliveries()[0].text, "reserved while private");
    let private_id = buffered.deliveries()[0].id.clone();
    settle(
        &d.reg,
        &worker,
        2,
        TurnStatus::Done,
        "pending while switching",
    );
    settle(
        &d.reg,
        &other,
        1,
        TurnStatus::Done,
        "other project delivery",
    );

    let transfer = d
        .reg
        .coordination
        .transfer(&d, Transfer::HandbackLive(&handback));
    tokio::pin!(transfer);
    tokio::select! {
        biased;
        early = &mut transfer => panic!("handed back across a buffered private claim: {early:?}"),
        _ = std::future::ready(()) => {}
    }
    // No new private claim may enter while Hand back drains the old one.
    assert!(
        poll_wait(&d, Some(&lead.id), &worker.id)
            .await
            .deliveries()
            .is_empty()
    );
    let others = poll_wait(&d, Some(&root.id), &other.id).await;
    assert_eq!(others.deliveries()[0].text, "other project delivery");
    others.commit().unwrap();
    assert_eq!(
        d.reg.authority(&lead.id).unwrap().unwrap().handler,
        ProjectHandler::Owner
    );

    // No socket receipt. Both result rows survive and stay private.
    drop(buffered);
    assert_eq!(
        transfer.await.unwrap().disposition,
        TransferDisposition::Applied
    );
    assert_eq!(durable_delivery_state(&d, &private_id), "pending");
    assert!(
        poll_wait(&d, Some(&lead.id), &worker.id)
            .await
            .deliveries()
            .is_empty()
    );
    assert!(
        poll_wait(&d, Some(&root.id), &worker.id)
            .await
            .deliveries()
            .is_empty()
    );
    let owner = poll_wait(&d, None, &worker.id).await;
    assert_eq!(
        owner
            .deliveries()
            .iter()
            .map(|item| item.text.as_str())
            .collect::<Vec<_>>(),
        ["reserved while private", "pending while switching"]
    );
}

#[tokio::test]
async fn queued_private_request_offer_drains_before_live_handback_and_stays_in_inbox() {
    let (_temp, d) = scratch_daemon();
    let (_root, lead, worker, handback) = held_branch(&d).await;
    let request = question("private-decision", &worker.id, 1);
    d.reg.open_request(&request, 1).unwrap();
    attach_parent(&d, &lead);
    let (_registration, mut offers, _) = bridge(d.clone(), lead.id.clone());
    pump_once(&d);
    let staged = offers.try_recv().unwrap();
    assert_eq!(staged.reservation.batch.requests[0].request.id, request.id);
    // Release the test lease to isolate the reservation fence. The offer
    // has not been admitted/written to a bridge socket and has no receipt.
    complete_test_lease(&d, &lead.id);

    let transfer = d
        .reg
        .coordination
        .transfer(&d, Transfer::HandbackLive(&handback));
    tokio::pin!(transfer);
    tokio::select! {
        biased;
        early = &mut transfer => panic!("handed back across a staged private offer: {early:?}"),
        _ = std::future::ready(()) => {}
    }
    drop(staged);
    assert_eq!(
        transfer.await.unwrap().disposition,
        TransferDisposition::Applied
    );
    assert_eq!(
        d.reg.private_request(&request.id).unwrap(),
        Some(lead.id.clone())
    );
    assert_eq!(d.reg.open_requests(Some(&worker.id)).unwrap(), [request]);
    assert!(!d.reg.has_pending_delivery(&lead.id).unwrap());

    // Fresh lease after Hand back. Remove retry delay so no false pass from
    // backoff: the suppressed request must not ride along with public mail.
    attach_parent(&d, &lead);
    d.deliveries.state.lock().unwrap().backoff.clear();
    settle(
        &d.reg,
        &worker,
        1,
        TurnStatus::Done,
        "ordinary delegated result",
    );
    pump_once(&d);
    let mut offer = offers.try_recv().unwrap();
    let claim = offer.admit(&d, "public-token".into()).unwrap().unwrap();
    assert_eq!(claim.kind, BridgeClaimKind::Deliveries);
    assert!(claim.text.contains("ordinary delegated result"));
    offer.accept();
    assert!(offers.try_recv().is_err());
}

#[tokio::test]
async fn protected_native_wait_can_finish_with_late_private_result_but_no_private_push() {
    let (_temp, d) = scratch_daemon();
    let (root, lead, worker, handback) = held_branch(&d).await;
    assert_eq!(
        d.reg
            .coordination
            .transfer(&d, Transfer::HandbackLive(&handback))
            .await
            .unwrap()
            .disposition,
        TransferDisposition::Applied
    );
    // Isolate routing from actor marker production. These rows model the
    // exact lead and child still finishing work at the handback revision.
    let c = rusqlite::Connection::open(d.cfg.paths.db()).unwrap();
    for id in [&lead.id, &worker.id] {
        c.execute(
            "INSERT INTO project_live_work(agent_id,lead_id,revision,active) VALUES (?1,?2,2,1)",
            rusqlite::params![id.0, lead.id.0],
        )
        .unwrap();
    }
    let decision = question("late-private-decision", &worker.id, 1);
    d.reg.open_request(&decision, 1).unwrap();
    assert_eq!(
        d.reg.private_request(&decision.id).unwrap(),
        Some(lead.id.clone())
    );
    settle(
        &d.reg,
        &worker,
        1,
        TurnStatus::Done,
        "late private child text",
    );
    settle(&d.reg, &lead, 1, TurnStatus::Done, "late private lead text");
    assert!(!d.reg.has_pending_delivery(&root.id).unwrap());
    assert!(
        poll_wait(&d, Some(&root.id), &worker.id)
            .await
            .deliveries()
            .is_empty()
    );
    assert!(
        d.reg
            .result_visible(&worker.id, true, Some(&root.id))
            .unwrap()
            .is_none()
    );
    assert_eq!(
        d.reg
            .result_visible(&worker.id, true, Some(&lead.id))
            .unwrap()
            .unwrap()
            .text,
        "late private child text"
    );

    let delegated = child(&d, "delegated-child", &lead);
    settle(
        &d.reg,
        &delegated,
        1,
        TurnStatus::Done,
        "ordinary mail waits for cleanup",
    );
    attach_parent(&d, &lead);
    let (_registration, mut offers, _) = bridge(d.clone(), lead.id.clone());
    pump_once(&d);
    assert!(offers.try_recv().is_err());
    assert!(!d.reg.has_pending_delivery(&lead.id).unwrap());
    complete_test_lease(&d, &lead.id);
    let claim = poll_wait(&d, Some(&lead.id), &worker.id).await;
    assert_eq!(claim.deliveries()[0].text, "late private child text");
    let boundary = Arc::new(tokio::sync::Notify::new());
    // A clean actor boundary cannot remove the protection while the
    // buffered response is still able to deliver private bytes.
    assert!(!d.reg.finish_protected_work(&lead.id, &boundary).unwrap());
    claim.commit().unwrap();
    tokio::time::timeout(Duration::from_secs(1), boundary.notified())
        .await
        .expect("released claim wakes the actor to recheck protection");
    assert!(d.reg.finish_protected_work(&lead.id, &boundary).unwrap());
    attach_parent(&d, &lead);
    assert!(
        d.reg
            .result_visible(&worker.id, true, Some(&lead.id))
            .unwrap()
            .is_none()
    );
    assert_eq!(
        d.reg.result(&worker.id, true).unwrap().unwrap().text,
        "late private child text"
    );
    settle(
        &d.reg,
        &worker,
        2,
        TurnStatus::Done,
        "another late private child text",
    );
    assert!(
        poll_wait(&d, Some(&lead.id), &worker.id)
            .await
            .deliveries()
            .is_empty()
    );
    assert!(d.reg.has_pending_delivery(&lead.id).unwrap());
    pump_once(&d);
    let mut ordinary = offers.try_recv().unwrap();
    let push = ordinary
        .admit(&d, "ordinary-after-cleanup".into())
        .unwrap()
        .unwrap();
    assert!(push.text.contains("ordinary mail waits for cleanup"));
    assert!(!push.text.contains("private"));
    ordinary.accept();
    assert!(!d.reg.has_pending_delivery(&lead.id).unwrap());
    assert!(offers.try_recv().is_err());
    assert_eq!(d.reg.open_requests(Some(&worker.id)).unwrap(), [decision]);

    let owner = poll_wait(&d, None, &lead.id).await;
    assert_eq!(owner.deliveries()[0].text, "late private lead text");
    assert!(owner.deliveries()[0].parent_id.is_none());
}
