use super::*;
use crate::registry::Transfer;
use demi_protocol::authority::ConfirmedOutcome;

fn answer(d: &Daemon, lead: &AgentId, id: &str) -> ConfirmedOutcome {
    let req = question(id, lead, 1);
    d.reg.open_request(&req, 1).unwrap();
    assert!(d.reg.claim_request_answer(&req.id).unwrap());
    let outcome = ConfirmedOutcome {
        request_id: req.id.clone(),
        agent_id: lead.clone(),
        text: "decision text".into(),
    };
    d.reg
        .finish_request_answer_with_outcome(&req.id, true, Some(&outcome))
        .unwrap();
    outcome
}

#[tokio::test]
async fn only_the_owner_can_delete_a_held_lead_and_failure_keeps_the_exact_hold() {
    let (tmp, d) = scratch_daemon();
    let t = tree(&d);
    let mut owner = Peer::new(&d, "cli", None).await;
    let take = t.take(0, None);
    let receipt: TransferReceipt = owner
        .result(rpc_method::PROJECT_TAKE_QUIET, json!(take))
        .await;
    let id = &t.lead.id;
    let remove = json!({"id":id});
    let outcome = answer(&d, id, "owner-answer");
    settle(&d.reg, &t.lead, 1, TurnStatus::Done, "private result");
    let status = || d.reg.authority_status(id, None).unwrap();
    let held = status();
    assert_eq!(held.confirmed_outcome, Some(outcome));
    assert_eq!(held.authority.as_ref(), Some(&receipt.authority));
    let refused = owner.call(rpc_method::AGENTS_REMOVE, remove.clone()).await;
    assert!(refused.error.unwrap().message.contains("children"));
    let _: Value = owner
        .result(rpc_method::AGENTS_REMOVE, json!({"id":t.worker.id}))
        .await;
    assert_eq!(status(), held);

    for (client, caller) in [
        ("bridge", &t.root.id),
        ("mcp", &t.lead.id),
        ("cli", &t.root.id),
        ("tui", &t.sibling.id),
    ] {
        let mut peer = Peer::new(&d, client, Some(caller)).await;
        peer.refusal(rpc_method::AGENTS_REMOVE, remove.clone())
            .await;
    }
    for kind in [None, Some(ClientKind::Mcp), Some(ClientKind::Bridge)] {
        assert!(admit_rpc(&d, rpc_method::AGENTS_REMOVE, &remove, None, kind).is_err());
    }
    let mut director = Peer::new(&d, "bridge", Some(&t.root.id)).await;
    assert!(
        director
            .call(rpc_method::AGENTS_CLEANUP_PLAN, remove.clone())
            .await
            .error
            .is_some()
    );
    assert!(d.reg.coordination.replace(&d.reg, &t.root.id).is_err());

    // Fail after the authority and result deletes, inside the same transaction.
    let db = rusqlite::Connection::open(d.cfg.paths.db()).unwrap();
    db.execute_batch("CREATE TRIGGER fail_delete BEFORE DELETE ON agents BEGIN SELECT RAISE(ABORT,'test rollback'); END").unwrap();
    let failure = owner.call(rpc_method::AGENTS_REMOVE, remove.clone()).await;
    assert!(failure.error.unwrap().message.contains("test rollback"));
    assert_eq!(status(), held);
    assert_eq!(d.reg.pending_deliveries().unwrap().len(), 1);
    director
        .refusal(rpc_method::AGENTS_RESULT, remove.clone())
        .await;
    assert!(d.reg.queued_returns().unwrap().is_empty());
    db.execute_batch("DROP TRIGGER fail_delete").unwrap();

    let _: Value = owner.result(rpc_method::AGENTS_REMOVE, remove).await;
    // A list or request push that sampled this project before deletion must
    // not interpret a missing lead as a public, unscoped agent.
    assert!(
        !d.reg
            .coordination
            .can_read(&d.reg, Some(&t.root.id), id)
            .unwrap()
    );
    assert!(
        d.reg
            .coordination
            .admit_delivery(
                &d.reg,
                Some(&t.root.id),
                id,
                None,
                Some(&RequestId::from("stale")),
                true
            )
            .is_err()
    );
    assert!(d.existing_handle(&t.root.id).is_none());
    assert!(d.existing_handle(id).is_none());
    let restarted = crate::daemon::test_support::daemon(tmp.path());
    let mut owner = Peer::new(&restarted, "tui", None).await;
    let reg = &restarted.reg;
    let after = reg.authority_status(id, None).unwrap();
    assert!(after.authority.is_none() && after.confirmed_outcome.is_none());
    assert_eq!(after.receipt.as_ref(), Some(&receipt));
    assert!(reg.pending_deliveries().unwrap().is_empty());
    assert!(reg.queued_returns().unwrap().is_empty());
    assert!(!reg.project_epochs().unwrap().contains_key(id));
    let replay: TransferReceipt = owner
        .result(rpc_method::PROJECT_TAKE_QUIET, json!(take))
        .await;
    assert_eq!(replay, receipt);
    owner
        .refusal(rpc_method::PROJECT_HANDBACK_LIVE, json!(t.quiet(1)))
        .await;
    let _replace = reg.coordination.replace(reg, &t.root.id).unwrap();
    let next = director_record("next".into());
    assert_eq!(
        reg.replace_director(&t.root.id, &next, None, None).unwrap(),
        [t.sibling.id]
    );
}

#[tokio::test]
async fn deletion_cannot_join_a_delegated_leads_unfinished_private_run() {
    let (_tmp, d) = scratch_daemon();
    let t = tree(&d);
    d.reg.remove_agent(&t.worker.id).unwrap();
    let mut owner = Peer::new(&d, "cli", None).await;
    let _: TransferReceipt = owner
        .result(rpc_method::PROJECT_TAKE_QUIET, json!(t.take(0, None)))
        .await;
    let id = &t.lead.id;
    let (_, changed) = d
        .reg
        .transfer_with_work(
            &Transfer::HandbackLive(&t.quiet(1)),
            None,
            std::slice::from_ref(id),
        )
        .unwrap();
    assert!(changed);
    for caller in [None, Some(&t.root.id)] {
        let error = admit_rpc(
            &d,
            rpc_method::AGENTS_REMOVE,
            &json!({"id":id}),
            caller,
            Some(ClientKind::Cli),
        )
        .err()
        .expect("must wait for protected work to finish");
        assert_eq!(error.message, "retry after private run");
    }
    assert!(d.reg.protected_work(id).unwrap());
    assert!(d.existing_handle(id).is_none());
}

#[tokio::test]
async fn deletion_pins_the_held_branch_and_a_racing_handback_cannot_resurrect_it() {
    let (_tmp, d) = scratch_daemon();
    let t = tree(&d);
    d.reg.remove_agent(&t.worker.id).unwrap();
    let gate = &d.reg.coordination;
    gate.transfer(&d, Transfer::TakeQuiet(&t.take(0, None)))
        .await
        .unwrap();
    let remove = json!({"id":t.lead.id});
    let admit = || {
        admit_rpc(
            &d,
            rpc_method::AGENTS_REMOVE,
            &remove,
            None,
            Some(ClientKind::Tui),
        )
    };
    let permits = admit().unwrap();
    let handback = t.quiet(1);
    let mut switching = Box::pin(gate.transfer(&d, Transfer::HandbackLive(&handback)));
    tokio::select! {
        biased;
        _ = &mut switching => panic!("transfer passed the in-flight removal"),
        _ = std::future::ready(()) => {}
    }
    assert!(admit().is_err());
    call(
        &d,
        rpc_method::AGENTS_REMOVE,
        remove.clone(),
        None,
        Some(ClientKind::Tui),
    )
    .await
    .unwrap();
    drop(permits);
    assert!(switching.await.is_err());
    assert!(!d.reg.director_has_boundary(&t.root.id).unwrap());
    assert!(d.reg.queued_returns().unwrap().is_empty());
}

#[tokio::test]
async fn a_queued_discussion_must_stop_but_its_held_opening_is_not_a_handback() {
    let (_tmp, d) = scratch_daemon();
    let (lead, intent) = crate::daemon::test_support::lightweight_opening(&d, "planning", "unsent");
    let mut owner = Peer::new(&d, "tui", None).await;
    let remove = json!({"id":lead.id});
    let queued = owner.call(rpc_method::AGENTS_REMOVE, remove.clone()).await;
    assert!(queued.error.unwrap().message.contains("stop"));
    assert_eq!(d.reg.queue().unwrap().len(), 1);
    assert!(
        d.cancel_queued(&lead.id, demi_protocol::daemon::StopMode::Park)
            .unwrap()
    );
    let p = project::ProjectRecoverHeldParams {
        id: lead.id.clone(),
        authority: authority::AuthorityFence {
            lead_id: lead.id.clone(),
            revision: 1,
        },
        expected_held_recovery: d.reg.held_batch_token(&lead.id).unwrap().unwrap(),
    };
    d.recover_held(&lead.id, p.clone()).unwrap();
    d.reg
        .set_held_prompts(&lead.id, &[intent.prompt.unwrap()])
        .unwrap();
    assert!(d.reg.held_recovery_status(&p).unwrap().is_some());
    let _: Value = owner.result(rpc_method::AGENTS_REMOVE, remove).await;
    assert!(d.reg.held_prompts(&lead.id).unwrap().is_empty());
    assert!(d.reg.held_recovery_status(&p).unwrap().is_none());
    assert!(d.reg.queue().unwrap().is_empty());
    assert!(d.reg.queued_returns().unwrap().is_empty());
    assert!(
        d.existing_handle(lead.parent_id.as_ref().unwrap())
            .is_none()
    );
}

#[tokio::test]
async fn a_dispatch_and_delete_cannot_commit_an_orphan_in_either_order() {
    let (_tmp, d) = scratch_daemon();
    let t = tree(&d);
    let reg = &d.reg;
    reg.coordination
        .transfer(&d, Transfer::TakeQuiet(&t.take(0, None)))
        .await
        .unwrap();

    // The actor checked for children before external cleanup; a previously
    // admitted dispatch could finish registration on either side of commit.
    assert!(reg.remove_agent(&t.lead.id).is_err());
    reg.remove_agent(&t.worker.id).unwrap();
    let dir = d.cfg.paths.agent_dir(&t.lead.id);
    std::fs::create_dir_all(&dir).unwrap();
    reg.insert_launch(&t.lead.id, 1).unwrap();
    let log = dir.join("events.1.log");
    std::fs::write(&log, "private turn").unwrap();
    let mut removing = Box::pin(d.remove(&t.lead.id, RemoveWorkspace::Keep));
    tokio::select! {
        biased;
        _ = &mut removing => panic!("expected asynchronous cleanup"),
        _ = std::future::ready(()) => {}
    }
    let staged = reg.insert_scheduled_agent(&t.worker, None, None);
    let deleted = removing.await;
    assert!(
        deleted.is_ok() || log.exists(),
        "refused after pruning logs: {deleted:?}"
    );
    deleted.unwrap();
    assert!(!reg.agent_exists(&t.lead.id).unwrap() && !log.exists());
    assert!(staged.is_err());
    assert!(reg.insert_scheduled_agent(&t.worker, None, None).is_err());
    assert!(!reg.agent_exists(&t.worker.id).unwrap());
}

fn launch_log(d: &Daemon, id: &AgentId) -> std::path::PathBuf {
    let dir = d.cfg.paths.agent_dir(id);
    std::fs::create_dir_all(&dir).unwrap();
    d.reg.insert_launch(id, 1).unwrap();
    let log = dir.join(crate::paths::events_log(1));
    std::fs::write(&log, "retained turn").unwrap();
    log
}

#[tokio::test]
async fn relay_claim_after_delete_admission_refuses_before_pruning_logs() {
    use crate::delivery::tests::{attach_parent, pump_once};

    let (_tmp, d) = scratch_daemon();
    let t = tree(&d);
    d.reg.remove_agent(&t.worker.id).unwrap();
    let id = &t.lead.id;
    let remove = json!({"id":id});
    let log = launch_log(&d, id);
    attach_parent(&d, &t.root);
    let (_bridge, mut deliveries, _) = crate::delivery::bridge(d.clone(), t.root.id.clone());
    answer(&d, id, "before");
    let permits = admit_rpc(
        &d,
        rpc_method::AGENTS_REMOVE,
        &remove,
        None,
        Some(ClientKind::Cli),
    )
    .unwrap();

    pump_once(&d);
    let relay = deliveries.try_recv().unwrap();
    let failure = call(
        &d,
        rpc_method::AGENTS_REMOVE,
        remove.clone(),
        None,
        Some(ClientKind::Cli),
    )
    .await
    .unwrap_err();
    assert!(failure.message.contains("delivery pending"));
    assert_eq!(std::fs::read_to_string(&log).unwrap(), "retained turn");
    assert!(d.reg.agent_exists(id).unwrap());
    // The registry-only deletion path must still enforce the durable fence.
    assert!(
        d.reg
            .remove_agent(id)
            .unwrap_err()
            .contains("delivery pending")
    );
    relay.accept();
    drop(permits);
    let mut owner = Peer::new(&d, "cli", None).await;
    let _: Value = owner.result(rpc_method::AGENTS_REMOVE, remove).await;
    assert!(!log.exists());
}

fn delete_with_queued_relay(fail_commit: bool) {
    use crate::delivery::tests::{attach_parent, pump_once};
    use tokio::sync::{mpsc::error::TryRecvError, oneshot};

    // Occupy the blocking thread so Remove cannot pass attachment cleanup
    // on its first poll, even if that job would otherwise finish immediately.
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap()
        .block_on(async {
            let (_tmp, d) = scratch_daemon();
            let t = tree(&d);
            d.reg.remove_agent(&t.worker.id).unwrap();
            let id = &t.lead.id;
            let log = launch_log(&d, id);
            attach_parent(&d, &t.root);
            let (_bridge, mut deliveries, _) = crate::delivery::bridge(d.clone(), t.root.id);
            answer(&d, id, "queued");
            let [queued] = d.reg.queued_returns().unwrap().try_into().unwrap();
            if fail_commit {
                let db = rusqlite::Connection::open(d.cfg.paths.db()).unwrap();
                db.execute_batch("CREATE TRIGGER fail_delete BEFORE DELETE ON agents BEGIN SELECT RAISE(ABORT,'test rollback'); END").unwrap();
            }
            let permits = admit_rpc(
                &d,
                rpc_method::AGENTS_REMOVE,
                &json!({"id":id}),
                None,
                Some(ClientKind::Cli),
            )
            .unwrap();
            let (started_tx, started) = oneshot::channel();
            let (release, release_rx) = oneshot::channel::<()>();
            let blocker = tokio::task::spawn_blocking(move || {
                started_tx.send(()).unwrap();
                let _ = release_rx.blocking_recv();
            });
            started.await.unwrap();
            let mut removing = Box::pin(d.remove(id, RemoveWorkspace::Keep));
            tokio::select! {
                biased;
                result = &mut removing => panic!("expected cleanup to be blocked; got {result:?}"),
                _ = std::future::ready(()) => {}
            }
            assert!(log.exists());
            pump_once(&d);
            assert!(matches!(deliveries.try_recv(), Err(TryRecvError::Empty)));
            assert!(d.reg.pending_project_note(id).unwrap().is_none());
            let [deferred] = d.reg.queued_returns().unwrap().try_into().unwrap();
            assert_eq!(deferred.operation, queued.operation);
            assert_eq!(deferred.text, queued.text);
            release.send(()).unwrap();
            blocker.await.unwrap();
            let result = removing.await;
            drop(permits);

            pump_once(&d);
            if fail_commit {
                assert!(result.unwrap_err().contains("test rollback"));
                assert!(d.reg.agent_exists(id).unwrap());
                let mut relay = deliveries.try_recv().unwrap();
                let claim = relay.admit(&d, "relay-after-refusal".into()).unwrap().unwrap();
                assert_eq!(claim.kind, BridgeClaimKind::OwnerDecision);
                assert_eq!(claim.text, queued.text);
                relay.accept();
                assert!(d.reg.pending_project_note(id).unwrap().is_none());
            } else {
                result.unwrap();
                assert!(!d.reg.agent_exists(id).unwrap() && !log.exists());
                assert!(matches!(deliveries.try_recv(), Err(TryRecvError::Empty)));
                assert!(!d.reg.begin_return_note(&queued).unwrap());
            }
            assert!(d.reg.queued_returns().unwrap().is_empty());
        });
}

#[test]
fn delete_defers_relay_during_cleanup_and_retires_it_on_commit() {
    delete_with_queued_relay(false);
}

#[test]
fn a_relay_deferred_during_failed_delete_is_delivered_later() {
    delete_with_queued_relay(true);
}
