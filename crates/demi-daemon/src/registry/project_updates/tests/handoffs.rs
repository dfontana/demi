use super::*;
use crate::registry::PendingHandoff;
use demi_protocol::project::{BlockedHandoff, HandoffTarget};

fn setup() -> (tempfile::TempDir, Registry, AgentRecord, AgentRecord) {
    let (dir, reg) = temp_registry();
    let director = director_record("director".into());
    reg.insert_agent(&director).unwrap();
    let lead = project_lead(&reg, &director, "lead");
    (dir, reg, director, lead)
}

fn blocked(reg: &Registry, lead: &AgentRecord, seq: u64, body: &str) {
    let s = witnessed(
        reg,
        lead,
        seq,
        ReportOutcome::Blocked,
        &format!("Outcome: blocked\r\n{body}"),
    );
    reg.settle(lead, 1, seq, Timestamp(seq), s, None).unwrap();
}

fn target(reg: &Registry, lead: &AgentRecord, seq: u64, turn: u32) -> HandoffTarget {
    HandoffTarget {
        authority: reg.authority(&lead.id).unwrap().unwrap(),
        delivery_id: observed(lead, 1, seq).delivery_id,
        turn,
    }
}

#[test]
fn dormant_reveal_and_dismiss_are_durable_exact_and_non_consuming() {
    let (dir, reg, director, lead) = setup();
    let prefix = "x".repeat(4095);
    let body = format!("{prefix}😀{}", "y".repeat(RESULT_TEXT_CAP));
    blocked(&reg, &lead, 7, &body);
    let item = target(&reg, &lead, 7, 1);
    let pending = reg.pending_deliveries().unwrap();
    assert!(reg.handoff_pending(&lead.id).unwrap());
    assert!(reg.blocked_handoff(&lead.id).unwrap().is_none());
    assert!(reg.dismiss_handoff(&item).is_err());
    drop(reg);

    let reopen = || Registry::open(&dir.path().join("demi.db")).unwrap();
    let reg = reopen();
    assert_eq!(
        reg.pending_handoffs().unwrap(),
        [PendingHandoff {
            target: item.clone(),
            visible: false,
            private: false,
        }]
    );
    assert!(reg.reveal_handoff(&item).unwrap());
    drop(reg);

    let reg = reopen();
    assert!(!reg.reveal_handoff(&item).unwrap());
    assert!(reg.pending_handoffs().unwrap()[0].visible);
    assert!(reg.row(&lead).unwrap().blocked_handoff.is_none());
    assert_eq!(
        reg.blocked_handoff(&lead.id).unwrap().unwrap(),
        BlockedHandoff {
            target: item.clone(),
            body: prefix,
            truncated: true,
            private: false,
        }
    );
    reg.dismiss_handoff(&item).unwrap();
    drop(reg);

    let reg = reopen();
    blocked(&reg, &lead, 7, "replay");
    assert!(!reg.handoff_pending(&lead.id).unwrap());
    assert!(reg.dismiss_handoff(&item).is_err());
    assert!(reg.open_requests(None).unwrap().is_empty());
    assert_eq!(reg.pending_deliveries().unwrap(), pending);
    assert_eq!(reg.new_lead_replies(&director.id).unwrap(), [lead.id]);
    assert!(
        reg.project_updates(ProjectUpdatesParams {
            director_id: director.id
        })
        .unwrap()
        .is_empty()
    );
}

#[test]
fn new_work_and_each_fresh_settlement_supersede_only_the_addressed_lead() {
    let (_dir, reg, director, lead) = setup();
    let other = project_lead(&reg, &director, "other");
    blocked(&reg, &other, 1, "Other lead");
    blocked(&reg, &lead, 4, "First");
    let first = target(&reg, &lead, 4, 1);
    assert!(reg.reveal_handoff(&first).unwrap());
    blocked(&reg, &lead, 9, "Second");
    blocked(&reg, &lead, 4, "replay of first");
    let second = target(&reg, &lead, 9, 2);
    assert_eq!(reg.pending_handoffs().unwrap().len(), 2);
    assert!(reg.blocked_handoff(&lead.id).unwrap().is_none());
    assert!(!reg.reveal_handoff(&first).unwrap());
    assert!(reg.reveal_handoff(&second).unwrap());
    assert!(reg.dismiss_handoff(&first).is_err());
    for stale in [
        target(&reg, &lead, 9, 1),
        target(&reg, &lead, 4, 2),
        target(&reg, &other, 9, 2),
    ] {
        assert!(reg.dismiss_handoff(&stale).is_err());
    }
    assert_eq!(
        reg.blocked_handoff(&lead.id).unwrap().unwrap().body,
        "Second"
    );
    assert!(reg.supersede_handoff(&lead.id).unwrap());
    assert!(!reg.supersede_handoff(&lead.id).unwrap());
    assert!(!reg.handoff_pending(&lead.id).unwrap());
    blocked(&reg, &lead, 10, "Third");
    settle(
        &reg,
        &lead,
        11,
        TurnStatus::Error,
        "Outcome: blocked\nError",
    );
    assert!(!reg.handoff_pending(&lead.id).unwrap());
    assert!(reg.handoff_pending(&other.id).unwrap());
}

#[test]
fn authority_is_current_but_private_result_stays_private_across_handback_and_claim() {
    let (_dir, reg, director, lead) = setup();
    blocked(&reg, &lead, 1, "Before Take");
    let delegated = target(&reg, &lead, 1, 1);
    let take = TakeParams {
        director_id: director.id.clone(),
        lead_id: lead.id.clone(),
        expected_revision: 0,
        operation_id: "take".into(),
        expected_open_request_id: None,
    };
    assert!(
        reg.transfer_authority(&Transfer::TakeQuiet(&take), None)
            .unwrap()
            .1
    );
    assert!(!reg.reveal_handoff(&delegated).unwrap());
    assert_eq!(
        reg.pending_handoffs().unwrap()[0].target,
        target(&reg, &lead, 1, 1)
    );
    blocked(&reg, &lead, 2, "Owner only");
    let held = target(&reg, &lead, 2, 2);
    assert!(reg.pending_handoffs().unwrap()[0].private);
    assert!(reg.reveal_handoff(&held).unwrap());
    let back = HandbackQuietParams {
        director_id: director.id.clone(),
        lead_id: lead.id.clone(),
        expected_revision: 1,
        operation_id: "return".into(),
    };
    assert!(
        reg.transfer_with_work(
            &Transfer::HandbackLive(&back),
            None,
            std::slice::from_ref(&lead.id)
        )
        .unwrap()
        .1
    );
    reg.delivery_state(
        std::slice::from_ref(&held.delivery_id),
        DeliveryState::Claimed,
    )
    .unwrap();
    assert!(reg.dismiss_handoff(&held).is_err());
    let current = reg.blocked_handoff(&lead.id).unwrap().unwrap();
    assert_eq!(current.target, target(&reg, &lead, 2, 2));
    let mut stale_epoch = current.target.clone();
    stale_epoch.authority.revision = 0;
    assert!(reg.dismiss_handoff(&stale_epoch).is_err());
    assert!(current.private);
    assert!(!current.truncated);
    assert!(!reg.reveal_handoff(&current.target).unwrap());
    reg.dismiss_handoff(&current.target).unwrap();
    // Even a fresh settlement under the delegated epoch can be protected.
    blocked(&reg, &lead, 3, "Still private");
    assert!(
        reg.finish_protected_work(&lead.id, &Default::default())
            .unwrap()
    );
    assert!(reg.pending_handoffs().unwrap()[0].private);
    assert!(
        reg.result_visible(&lead.id, true, Some(&director.id))
            .unwrap()
            .is_none()
    );
}

#[test]
fn only_new_verified_direct_lead_reports_enter_and_removed_results_cascade() {
    let (dir, reg, _director, lead) = setup();
    settle(
        &reg,
        &lead,
        1,
        TurnStatus::Done,
        "Outcome: blocked\nUnverified",
    );
    assert!(!reg.handoff_pending(&lead.id).unwrap());
    blocked(&reg, &lead, 2, " \t");
    assert!(!reg.handoff_pending(&lead.id).unwrap());
    let mut failed = witnessed(
        &reg,
        &lead,
        3,
        ReportOutcome::Blocked,
        "Outcome: blocked\nFailed",
    );
    failed.status = TurnStatus::Error;
    reg.settle(&lead, 1, 3, Timestamp(3), failed, None).unwrap();
    assert!(!reg.handoff_pending(&lead.id).unwrap());
    settle_complete_for_test(&reg, &lead, 4, "Outcome: blocked\nQuoted text");
    assert!(reg.pending_handoffs().unwrap().is_empty());
    blocked(&reg, &lead, 5, "Legacy verified blocked");
    reg.exec("DROP TABLE project_blocked_handoffs", []).unwrap();
    drop(reg);

    let reg = Registry::open(&dir.path().join("demi.db")).unwrap();
    assert_eq!(
        reg.last_settled_turn(&lead.id)
            .unwrap()
            .unwrap()
            .report_outcome,
        Some(ReportOutcome::Blocked)
    );
    blocked(&reg, &lead, 5, "same identity");
    assert!(!reg.handoff_pending(&lead.id).unwrap());
    blocked(&reg, &lead, 6, "Fresh");
    let child = project_lead(&reg, &lead, "child");
    blocked(&reg, &child, 1, "Nested");
    assert!(!reg.handoff_pending(&child.id).unwrap());
    assert!(reg.handoff_pending(&lead.id).unwrap());
    reg.remove_agent(&child.id).unwrap();
    reg.remove_agent(&lead.id).unwrap();
    let remaining: u32 = reg
        .with(|c| {
            c.query_row("SELECT COUNT(*) FROM project_blocked_handoffs", [], |r| {
                r.get(0)
            })
        })
        .unwrap();
    assert_eq!(remaining, 0);
}

#[test]
fn a_replaced_lead_session_cannot_receive_a_reply_for_its_predecessor() {
    let (_dir, reg, _director, lead) = setup();
    blocked(&reg, &lead, 1, "Original session");
    let original = target(&reg, &lead, 1, 1);
    assert!(reg.reveal_handoff(&original).unwrap());
    assert!(reg.blocked_handoff(&lead.id).unwrap().is_some());
    reg.with(|c| {
        c.execute(
            "UPDATE agents SET session_ref=?2 WHERE id=?1",
            params![
                lead.id.0,
                to_json(&demi_protocol::agent::SessionRef::Pi {
                    session_file: "other".into()
                })
            ],
        )
    })
    .unwrap();
    assert!(reg.blocked_handoff(&lead.id).unwrap().is_none());
}

#[test]
fn director_replacement_never_retargets_a_handoff() {
    let (_dir, reg, director, lead) = setup();
    blocked(&reg, &lead, 1, "For original director");
    let old = target(&reg, &lead, 1, 1);
    assert!(reg.reveal_handoff(&old).unwrap());
    let next = director_record("replacement".into());
    reg.replace_director(&director.id, &next, None, None)
        .unwrap();
    assert!(reg.pending_handoffs().unwrap().is_empty());
    assert!(reg.blocked_handoff(&lead.id).unwrap().is_none());
    assert!(reg.dismiss_handoff(&old).is_err());
    let lead = reg.require_agent(&lead.id).unwrap();
    blocked(&reg, &lead, 2, "For replacement");
    assert!(reg.reveal_handoff(&target(&reg, &lead, 2, 2)).unwrap());
    assert!(reg.dismiss_handoff(&old).is_err());
}
