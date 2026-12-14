use super::*;
use crate::daemon::test_support::{lightweight_opening, scratch_daemon};

#[tokio::test]
async fn reconcile_holds_reserved_opening_but_never_recovers_a_claim() {
    for state in ["queued", "reserved", "claimed"] {
        let (_tmp, d) = scratch_daemon();
        let text = "  /tmp/exact opening\n   Indented  ";
        let (lead, intent) = lightweight_opening(&d, "planning", text);
        if state != "queued" {
            let seq = d.reg.reserve_opening(&lead.id, &intent).unwrap().unwrap();
            if state == "claimed" {
                assert_eq!(
                    d.reg
                        .claim_opening(&lead.id, seq)
                        .unwrap()
                        .unwrap()
                        .prompt
                        .unwrap()
                        .text,
                    text
                );
                assert!(d.reg.claim_opening(&lead.id, seq).unwrap().is_none());
            }
        }
        d.reconcile().await.unwrap();
        d.reconcile().await.unwrap();
        let rec = d.reg.require_agent(&lead.id).unwrap();
        let row = d.owner_row(&rec).unwrap();
        assert!(d.reg.latest_launch(&lead.id).unwrap().is_none());
        if state == "queued" {
            assert_eq!(rec.lifecycle, Lifecycle::Queued);
            assert_eq!(
                d.reg.queue().unwrap()[0].2.prompt.as_ref().unwrap().text,
                text
            );
        } else {
            assert!(matches!(rec.lifecycle, Lifecycle::Failed { .. }));
            assert!(d.reg.queue().unwrap().is_empty());
        }
        assert_eq!(row.held_recovery.is_some(), state == "reserved");
        let held = d.reg.held_prompts(&lead.id).unwrap();
        assert_eq!(
            held.iter().map(|p| p.text.as_str()).collect::<Vec<_>>(),
            if state == "reserved" {
                vec![text]
            } else {
                vec![]
            }
        );
    }
}

#[test]
fn receipt_write_failure_rolls_back_the_batch_clear() {
    let (_tmp, d) = scratch_daemon();
    let (lead, _) = lightweight_opening(&d, "planning", "exact unsent");
    assert!(
        d.cancel_queued(&lead.id, demi_protocol::daemon::StopMode::Park)
            .unwrap()
    );
    let row = d
        .owner_row(&d.reg.require_agent(&lead.id).unwrap())
        .unwrap();
    let p = ProjectRecoverHeldParams {
        id: lead.id.clone(),
        authority: demi_protocol::authority::AuthorityFence {
            lead_id: lead.id.clone(),
            revision: 1,
        },
        expected_held_recovery: row.held_recovery.unwrap(),
    };
    let db = rusqlite::Connection::open(d.cfg.paths.db()).unwrap();
    db.execute_batch("CREATE TRIGGER refuse_receipt BEFORE INSERT ON lightweight_held_recovery_receipts BEGIN SELECT RAISE(ABORT, 'refuse receipt'); END;").unwrap();
    assert!(matches!(
        d.recover_held(&lead.id, p.clone()),
        Err(TxError::Sql(_))
    ));
    assert!(d.reg.held_recovery_status(&p).unwrap().is_none());
    assert_eq!(
        d.reg.held_batch_token(&lead.id).unwrap().as_deref(),
        Some(p.expected_held_recovery.as_str())
    );
    assert_eq!(
        d.reg.held_prompts(&lead.id).unwrap()[0].text,
        "exact unsent"
    );
}

#[test]
fn latest_recovery_handle_follows_insert_order_and_survives_handback() {
    let (_tmp, d) = scratch_daemon();
    let (lead, intent) = lightweight_opening(&d, "planning", "exact unsent");
    assert!(
        d.cancel_queued(&lead.id, demi_protocol::daemon::StopMode::Park)
            .unwrap()
    );
    let rec = d.reg.require_agent(&lead.id).unwrap();
    let mut handles = Vec::new();
    for _ in 0..2 {
        d.reg
            .set_held_prompts(
                &lead.id,
                std::slice::from_ref(intent.prompt.as_ref().unwrap()),
            )
            .unwrap();
        let p = ProjectRecoverHeldParams {
            id: lead.id.clone(),
            authority: demi_protocol::authority::AuthorityFence {
                lead_id: lead.id.clone(),
                revision: 1,
            },
            expected_held_recovery: d.owner_row(&rec).unwrap().held_recovery.unwrap(),
        };
        d.recover_held(&lead.id, p.clone()).unwrap();
        handles.push(p);
    }
    assert_ne!(handles[0], handles[1]);
    let request = demi_protocol::authority::HandbackParams {
        lead_id: lead.id.clone(),
        director_id: lead.parent_id.unwrap(),
        expected_revision: 1,
        expected_outcome_id: None,
        operation_id: ulid(),
        note: "Continue later".into(),
    };
    let (_, changed) = d
        .reg
        .transfer_authority(&crate::registry::Transfer::Handback(&request), None)
        .unwrap();
    assert!(changed);
    let row = d.owner_row(&rec).unwrap();
    assert_eq!(
        row.project_authority.unwrap().handler,
        ProjectHandler::Director
    );
    assert_eq!(row.last_held_recovery.as_ref(), handles.last());
    assert!(d.reg.row(&rec).unwrap().last_held_recovery.is_none());
}

#[test]
fn stale_admission_cannot_claim_a_later_reservation() {
    let (_tmp, d) = scratch_daemon();
    let (lead, intent) = lightweight_opening(&d, "planning", "opening");
    let first = d.reg.reserve_opening(&lead.id, &intent).unwrap().unwrap();
    assert!(
        d.cancel_queued(&lead.id, demi_protocol::daemon::StopMode::Park)
            .unwrap()
    );
    d.reg.schedule(&lead.id, None, Some(&intent), true).unwrap();
    let next = d.reg.reserve_opening(&lead.id, &intent).unwrap().unwrap();
    assert_ne!(first, next);
    assert!(d.reg.claim_opening(&lead.id, first).unwrap().is_none());
    assert!(d.reg.claim_opening(&lead.id, next).unwrap().is_some());
}
