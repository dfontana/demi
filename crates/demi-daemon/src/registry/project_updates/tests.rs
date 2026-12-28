use super::super::{AgentRecord, Transfer};
use super::*;
use crate::daemon::test_support::{director_record, question, record, settle, temp_registry};
use demi_adapters::driver::Settlement;
use demi_protocol::authority::{HandbackQuietParams, ProjectHandler, TakeParams};
use demi_protocol::interaction::CloseOutcome;

mod handoffs;

fn project_lead(reg: &Registry, director: &AgentRecord, id: &str) -> AgentRecord {
    let mut lead = record(id.into());
    lead.parent_id = Some(director.id.clone());
    lead.spec.parent_id.clone_from(&lead.parent_id);
    lead.depth = director.depth + 1;
    lead.lifecycle = Lifecycle::Running;
    reg.insert_agent(&lead).unwrap();
    reg.insert_launch(&lead.id, 1).unwrap();
    lead
}

fn witnessed(
    reg: &Registry,
    worker: &AgentRecord,
    seq: u64,
    outcome: ReportOutcome,
    text: &str,
) -> Settlement {
    Settlement {
        source_message_id: Some(format!("source-{seq}")),
        status: TurnStatus::Done,
        text: text.into(),
        error: None,
        usage: None,
        report: Some(ReportWitness {
            authority: reg.authority(&worker.id).unwrap().unwrap(),
            outcome,
        }),
    }
}

fn observed(lead: &AgentRecord, launch: u32, seq: u64) -> ObservedUpdate {
    ObservedUpdate {
        lead_id: lead.id.clone(),
        delivery_id: DeliveryId(format!("{}/{launch}/{seq}", lead.id)),
    }
}

fn selected(director: &AgentRecord, lead: &AgentRecord, seq: u64) -> AckUpdatesParams {
    AckUpdatesParams {
        director_id: director.id.clone(),
        observed: vec![observed(lead, 1, seq)],
    }
}

pub(in crate::registry) fn settle_complete_for_test(
    reg: &Registry,
    lead: &AgentRecord,
    seq: u64,
    body: &str,
) {
    let s = witnessed(
        reg,
        lead,
        seq,
        ReportOutcome::Complete,
        &format!("Outcome: complete\n{body}"),
    );
    reg.settle(lead, 1, seq, Timestamp(seq), s, None).unwrap();
}

#[test]
fn ack_is_exact_monotonic_durable_and_non_consuming() {
    let (dir, reg) = temp_registry();
    let director = director_record("director".into());
    reg.insert_agent(&director).unwrap();
    let lead = project_lead(&reg, &director, "lead");
    let other = project_lead(&reg, &director, "other");
    let params = ProjectUpdatesParams {
        director_id: director.id.clone(),
    };
    settle_complete_for_test(&reg, &lead, 1, "observed lead result");
    settle_complete_for_test(&reg, &other, 2, "other project result");
    let old = reg
        .project_updates(params.clone())
        .unwrap()
        .into_iter()
        .find(|row| row.scope.lead_id == lead.id)
        .unwrap();
    let old = ObservedUpdate {
        lead_id: lead.id.clone(),
        delivery_id: old.latest,
    };
    settle_complete_for_test(&reg, &lead, 3, "new arrival before cutoff");
    let pending = reg.pending_deliveries().unwrap();
    let new = reg.new_lead_replies(&director.id).unwrap();
    let ack = |observed| AckUpdatesParams {
        director_id: director.id.clone(),
        observed,
    };
    // Even a compatible legacy client cannot clear two valid projects at once.
    assert!(reg.acknowledge_updates(ack(vec![])).is_err());
    assert!(
        reg.acknowledge_updates(ack(vec![old.clone(), observed(&other, 1, 2)]))
            .is_err()
    );
    assert!(
        reg.acknowledge_updates(ack(vec![ObservedUpdate {
            lead_id: other.id.clone(),
            delivery_id: old.delivery_id.clone(),
        }]))
        .is_err()
    );
    assert!(
        reg.project_updates(params.clone())
            .unwrap()
            .iter()
            .all(|p| p.checkpoint.is_none())
    );
    assert_eq!(
        reg.acknowledge_updates(ack(vec![old.clone()])).unwrap(),
        std::slice::from_ref(&old)
    );
    drop(reg);
    let reg = Registry::open(&dir.path().join("demi.db")).unwrap();
    let rows = reg.project_updates(params.clone()).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].scope.lead_id, lead.id);
    assert_eq!(rows[0].checkpoint, Some(old.delivery_id.clone()));
    assert_eq!(rows[0].turn, 2);
    let latest = ObservedUpdate {
        lead_id: lead.id.clone(),
        delivery_id: rows[0].latest.clone(),
    };
    assert_eq!(
        reg.acknowledge_updates(ack(vec![latest.clone()])).unwrap(),
        std::slice::from_ref(&latest)
    );
    assert_eq!(reg.acknowledge_updates(ack(vec![old])).unwrap(), [latest]);
    let after = reg.project_updates(params).unwrap();
    assert_eq!(after.len(), 1);
    assert_eq!(after[0].scope.lead_id, other.id);
    assert_eq!(reg.pending_deliveries().unwrap(), pending);
    assert_eq!(reg.new_lead_replies(&director.id).unwrap(), new);
}

#[test]
fn only_verified_complete_updates_and_excerpt_is_exact_after_many_turns() {
    let (_dir, reg) = temp_registry();
    let director = director_record("director".into());
    reg.insert_agent(&director).unwrap();
    let lead = project_lead(&reg, &director, "lead");
    let params = ProjectUpdatesParams {
        director_id: director.id.clone(),
    };
    let body_prefix = "a".repeat(RESULT_TEXT_CAP - 1);
    let raw = format!("Outcome: complete\r\n{body_prefix}😀 ending");
    let s = witnessed(&reg, &lead, 1, ReportOutcome::Complete, &raw);
    reg.settle(&lead, 1, 1, Timestamp(1), s, None).unwrap();
    assert_eq!(reg.result(&lead.id, true).unwrap().unwrap().text, raw);
    let summary = || reg.last_settled_turn(&lead.id).unwrap().unwrap();
    assert_eq!(summary().report_outcome, Some(ReportOutcome::Complete));
    let invalid = [
        (
            "Outcome: chat\nOrdinary reply",
            ReportOutcome::Chat,
            Some(ReportOutcome::Chat),
        ),
        (
            "Outcome: blocked\nWaiting on review",
            ReportOutcome::Blocked,
            Some(ReportOutcome::Blocked),
        ),
        (
            "No outcome even after correction",
            ReportOutcome::Missing,
            Some(ReportOutcome::Missing),
        ),
        ("Outcome: complete\n \t", ReportOutcome::Complete, None),
        (
            "Outcome: chat\nConflicting evidence",
            ReportOutcome::Complete,
            None,
        ),
    ];
    for (i, (text, claimed, expected)) in invalid.into_iter().enumerate() {
        let seq = i as u64 + 2;
        let s = witnessed(&reg, &lead, seq, claimed, text);
        reg.settle(&lead, 1, seq, Timestamp(seq), s, None).unwrap();
        assert_eq!(summary().report_outcome, expected);
        assert_eq!(reg.result(&lead.id, true).unwrap().unwrap().text, text);
        let wrong = selected(&director, &lead, seq);
        assert!(reg.project_report(wrong.clone()).is_err());
        assert!(matches!(
            reg.acknowledge_updates(wrong),
            Err(TxError::Refused(_))
        ));
    }
    for seq in 7..=100 {
        settle(
            &reg,
            &lead,
            seq,
            TurnStatus::Done,
            "Outcome: complete\nUnwitnessed prose",
        );
    }
    assert_eq!(summary().turn, 100);
    assert_eq!(summary().report_outcome, None);
    let exact = selected(&director, &lead, 1);
    assert_eq!(
        reg.project_updates(params).unwrap()[0].latest,
        exact.observed[0].delivery_id
    );
    let page = reg.project_report(exact.clone()).unwrap();
    assert!(page.older_before.is_none());
    let [item] = page.replies.as_slice() else {
        panic!("not an exact report")
    };
    assert_eq!(item.reply.id, exact.observed[0].delivery_id);
    assert_eq!(item.reply.result.text, body_prefix);
    assert!(item.reply.result.truncated);
    assert!(!item.seen);
    let mut not_single = exact.clone();
    not_single.observed.push(exact.observed[0].clone());
    assert!(reg.project_report(not_single).is_err());
    let mut wrong_lane = exact;
    wrong_lane.observed[0].lead_id = project_lead(&reg, &director, "other").id;
    assert!(reg.project_report(wrong_lane).is_err());
}

#[test]
fn stale_authority_is_refused_but_handback_keeps_accepted_report() {
    let (_dir, reg) = temp_registry();
    let director = director_record("director".into());
    reg.insert_agent(&director).unwrap();
    let lead = project_lead(&reg, &director, "lead");
    let stale = witnessed(
        &reg,
        &lead,
        1,
        ReportOutcome::Complete,
        "Outcome: complete\nOld epoch",
    );
    let (hold, changed) = reg
        .transfer_authority(
            &Transfer::TakeQuiet(&TakeParams {
                director_id: director.id.clone(),
                lead_id: lead.id.clone(),
                expected_revision: 0,
                operation_id: "take".into(),
                expected_open_request_id: None,
            }),
            None,
        )
        .unwrap();
    assert!(changed);
    assert_eq!(hold.authority.handler, ProjectHandler::Owner);
    reg.settle(&lead, 1, 1, Timestamp(1), stale, None).unwrap();
    assert!(reg.project_report(selected(&director, &lead, 1)).is_err());
    settle_complete_for_test(&reg, &lead, 2, "Owner's report");
    let late = witnessed(
        &reg,
        &lead,
        3,
        ReportOutcome::Complete,
        "Outcome: complete\nLate owner epoch",
    );
    assert!(
        reg.transfer_authority(
            &Transfer::HandbackQuiet(&HandbackQuietParams {
                director_id: director.id.clone(),
                lead_id: lead.id.clone(),
                expected_revision: hold.authority.revision,
                operation_id: "handback".into(),
            }),
            None
        )
        .unwrap()
        .1
    );
    reg.settle(&lead, 1, 3, Timestamp(3), late, None).unwrap();
    assert!(reg.project_report(selected(&director, &lead, 3)).is_err());
    let p = selected(&director, &lead, 2);
    assert_eq!(
        reg.project_report(p.clone()).unwrap().replies[0]
            .reply
            .result
            .text,
        "Owner's report"
    );
    assert_eq!(reg.acknowledge_updates(p.clone()).unwrap(), p.observed);
}

#[test]
fn old_launch_reused_source_failed_and_nested_settlements_never_promote() {
    let (_dir, reg) = temp_registry();
    let director = director_record("director".into());
    reg.insert_agent(&director).unwrap();
    let lead = project_lead(&reg, &director, "lead");
    let child = project_lead(&reg, &lead, "child");
    let mut s = witnessed(
        &reg,
        &lead,
        1,
        ReportOutcome::Complete,
        "Outcome: complete\nReport",
    );
    let summary = || reg.last_settled_turn(&lead.id).unwrap().unwrap();
    // A failed turn still spent this assistant identity.
    let failed = Settlement {
        status: TurnStatus::Error,
        ..s.clone()
    };
    reg.settle(&lead, 1, 1, Timestamp(1), failed, None).unwrap();
    assert_eq!(summary().status, TurnStatus::Error);
    assert_eq!(summary().report_outcome, None);
    reg.settle(&lead, 1, 2, Timestamp(2), s.clone(), None)
        .unwrap();
    assert_eq!(summary().report_outcome, None);
    // Even a fresh identity cannot report from a missing source or a stale launch.
    s.source_message_id = None;
    reg.settle(&lead, 1, 3, Timestamp(3), s, None).unwrap();
    assert_eq!(summary().report_outcome, None);
    reg.insert_launch(&lead.id, 2).unwrap();
    let s = witnessed(
        &reg,
        &lead,
        4,
        ReportOutcome::Complete,
        "Outcome: complete\nLate launch",
    );
    reg.settle(&lead, 1, 4, Timestamp(4), s, None).unwrap();
    assert_eq!(summary().report_outcome, None);
    reg.set_last_seq(&lead.id, 2, 10).unwrap();
    let s = witnessed(
        &reg,
        &lead,
        5,
        ReportOutcome::Complete,
        "Outcome: complete\nOld record",
    );
    reg.settle(&lead, 2, 5, Timestamp(5), s, None).unwrap();
    assert_eq!(summary().report_outcome, None);
    let s = witnessed(
        &reg,
        &child,
        6,
        ReportOutcome::Complete,
        "Outcome: complete\nNested child",
    );
    reg.settle(&child, 1, 6, Timestamp(6), s, None).unwrap();
    assert_eq!(
        reg.last_settled_turn(&child.id)
            .unwrap()
            .unwrap()
            .report_outcome,
        None
    );
    assert!(
        reg.project_updates(ProjectUpdatesParams {
            director_id: director.id
        })
        .unwrap()
        .is_empty()
    );
}

#[test]
fn durable_branch_blockers_refuse_report_without_affecting_normal_delivery() {
    let (_dir, reg) = temp_registry();
    let director = director_record("director".into());
    reg.insert_agent(&director).unwrap();
    let lead = project_lead(&reg, &director, "lead");
    let child = project_lead(&reg, &lead, "child");
    let other = project_lead(&reg, &director, "other");
    reg.open_request(&question("other", &other.id, 1), 1)
        .unwrap();
    assert!(reg.report_branch_clear(&lead.id).unwrap());
    let child_request = question("waiting", &child.id, 2);
    reg.open_request(&child_request, 1).unwrap();
    let check = |seq| {
        assert!(!reg.report_branch_clear(&lead.id).unwrap());
        settle_complete_for_test(&reg, &lead, seq, "Still blocked");
        assert!(reg.project_report(selected(&director, &lead, seq)).is_err());
        assert_eq!(
            reg.result(&lead.id, true).unwrap().unwrap().text,
            "Outcome: complete\nStill blocked"
        );
    };
    check(1);
    reg.close_request(&child_request.id, CloseOutcome::Cancelled)
        .unwrap();
    reg.set_held_prompts(
        &child.id,
        &[crate::admission::Prompt {
            files: None,
            text: "Held input".into(),
            origin: demi_protocol::meta::Origin::Human,
            mode: demi_protocol::daemon::SendMode::Auto,
        }],
    )
    .unwrap();
    check(2);
    reg.set_held_prompts(&child.id, &[]).unwrap();
    assert!(reg.begin_panel_intent(&child.id, 1, "job").unwrap());
    check(3);
    assert!(reg.finish_panel_intent(&child.id, 1, "job").unwrap());
    settle(&reg, &child, 4, TurnStatus::Done, "Normal incoming result");
    check(4);
    let delivery = observed(&child, 1, 4).delivery_id;
    assert!(
        reg.pending_deliveries()
            .unwrap()
            .iter()
            .any(|d| d.id == delivery)
    );
    reg.delivery_state(&[delivery], DeliveryState::Claimed)
        .unwrap();
    assert!(reg.report_branch_clear(&lead.id).unwrap());
    settle_complete_for_test(&reg, &lead, 5, "Branch clear now");
    assert!(reg.project_report(selected(&director, &lead, 5)).is_ok());
    assert_eq!(reg.pending_deliveries().unwrap().len(), 5);
}

#[test]
fn late_private_child_blocks_only_while_the_branch_can_receive_it() {
    let (dir, reg) = temp_registry();
    let director = director_record("director".into());
    reg.insert_agent(&director).unwrap();
    let lead = project_lead(&reg, &director, "lead");
    let child = project_lead(&reg, &lead, "child");
    let take = |reg: &Registry, revision| {
        let params = TakeParams {
            director_id: director.id.clone(),
            lead_id: lead.id.clone(),
            expected_revision: revision,
            operation_id: format!("take-{revision}"),
            expected_open_request_id: None,
        };
        assert!(
            reg.transfer_authority(&Transfer::TakeQuiet(&params), None)
                .unwrap()
                .1
        );
    };
    let hand_back = |reg: &Registry, revision, protected: &[AgentId]| {
        let params = HandbackQuietParams {
            director_id: director.id.clone(),
            lead_id: lead.id.clone(),
            expected_revision: revision,
            operation_id: format!("return-{revision}"),
        };
        assert!(
            reg.transfer_with_work(&Transfer::HandbackLive(&params), None, protected)
                .unwrap()
                .1
        );
    };
    take(&reg, 0);
    hand_back(&reg, 1, &[lead.id.clone(), child.id.clone()]);
    settle(&reg, &child, 1, TurnStatus::Done, "Private result");
    let boundary = Default::default();
    assert!(reg.finish_protected_work(&child.id, &boundary).unwrap());
    assert!(
        !reg.report_branch_clear(&lead.id).unwrap(),
        "protected lead can still wait"
    );
    assert!(reg.finish_protected_work(&lead.id, &boundary).unwrap());
    assert!(reg.report_branch_clear(&lead.id).unwrap());
    let pending = reg.pending_deliveries().unwrap();
    assert_eq!(pending.len(), 1);
    drop(reg);

    let reg = Registry::open(&dir.path().join("demi.db")).unwrap();
    assert!(reg.report_branch_clear(&lead.id).unwrap());
    take(&reg, 2);
    assert!(
        !reg.report_branch_clear(&lead.id).unwrap(),
        "owner handling restores private delivery"
    );
    hand_back(&reg, 3, &[]);
    assert!(reg.report_branch_clear(&lead.id).unwrap());
    assert!(
        reg.result_visible(&child.id, true, Some(&lead.id))
            .unwrap()
            .is_none()
    );
    assert_eq!(reg.pending_deliveries().unwrap(), pending);
    settle(
        &reg,
        &lead,
        1,
        TurnStatus::Done,
        "Outcome: complete\nUnverified",
    );
    assert!(reg.project_report(selected(&director, &lead, 1)).is_err());
    settle_complete_for_test(&reg, &lead, 2, "New shared report");
    assert!(reg.project_report(selected(&director, &lead, 2)).is_ok());
    assert_eq!(reg.pending_deliveries().unwrap()[0], pending[0]);
    settle(&reg, &child, 2, TurnStatus::Done, "New shared result");
    assert!(!reg.report_branch_clear(&lead.id).unwrap());
}

#[test]
fn settlement_rechecks_recorded_writer_state_after_preflight() {
    use crate::attach::Lease;
    use demi_protocol::agent::StopReason;
    use demi_protocol::attach::AttachStatus;
    use demi_protocol::daemon::StopMode;

    let (_dir, reg) = temp_registry();
    let director = director_record("director".into());
    reg.insert_agent(&director).unwrap();
    let lead = project_lead(&reg, &director, "lead");
    let child = project_lead(&reg, &lead, "child");
    reg.set_status(&lead.id, RunStatus::Thinking).unwrap();
    assert!(reg.report_branch_clear(&lead.id).unwrap());
    let before = witnessed(
        &reg,
        &lead,
        1,
        ReportOutcome::Complete,
        "Outcome: complete\nPreflight passed",
    );
    reg.set_status(&child.id, RunStatus::Thinking).unwrap();
    reg.settle(&lead, 1, 1, Timestamp(1), before, None).unwrap();
    assert!(reg.project_report(selected(&director, &lead, 1)).is_err());
    let blocked = |seq| {
        assert!(!reg.report_branch_clear(&lead.id).unwrap());
        settle_complete_for_test(&reg, &lead, seq, "No report while a writer is busy");
        assert!(reg.project_report(selected(&director, &lead, seq)).is_err());
    };
    for (seq, lifecycle) in [
        (2, Lifecycle::Queued),
        (3, Lifecycle::Starting),
        (4, Lifecycle::Attached),
    ] {
        reg.set_lifecycle(&child.id, &lifecycle).unwrap();
        blocked(seq);
    }
    reg.set_lifecycle(&child.id, &Lifecycle::Running).unwrap();
    reg.set_status(&child.id, RunStatus::Idle).unwrap();
    reg.set_stop_intent(&child.id, Some(StopMode::Kill))
        .unwrap();
    blocked(5);
    reg.set_stop_intent(&child.id, None).unwrap();
    let mut lease = Lease {
        status: AttachStatus {
            lease_id: "lease".into(),
            state: LeaseState::Releasing,
            zmx_session: "unused".into(),
            started_at: Timestamp(6),
            notice: None,
        },
        exit: "/unused".into(),
        force: false,
        since: None,
    };
    reg.save_lease(&child.id, &lease).unwrap();
    blocked(6);
    lease.status.state = LeaseState::Completed;
    reg.save_lease(&child.id, &lease).unwrap();
    // Resolved terminal writers may retain old turn statuses.
    reg.set_status(&child.id, RunStatus::Thinking).unwrap();
    for (seq, lifecycle) in [
        (7, Lifecycle::Stopped(StopReason::User)),
        (
            8,
            Lifecycle::Failed {
                message: "past exit".into(),
            },
        ),
    ] {
        reg.set_lifecycle(&child.id, &lifecycle).unwrap();
        assert!(reg.report_branch_clear(&lead.id).unwrap());
        settle_complete_for_test(&reg, &lead, seq, "No competing writer now");
        assert!(reg.project_report(selected(&director, &lead, seq)).is_ok());
    }
}

#[test]
fn witnessed_blank_reply_records_missing_without_a_history_edge() {
    use demi_protocol::project::LeadRepliesParams;

    let (_dir, reg) = temp_registry();
    let director = director_record("director".into());
    reg.insert_agent(&director).unwrap();
    let lead = project_lead(&reg, &director, "lead");
    for (seq, text) in [(1, ""), (2, " \t\n")] {
        let blank = witnessed(&reg, &lead, seq, ReportOutcome::Missing, text);
        reg.settle(&lead, 1, seq, Timestamp(seq), blank, None)
            .unwrap();
        let summary = reg.last_settled_turn(&lead.id).unwrap().unwrap();
        assert_eq!(summary.report_outcome, Some(ReportOutcome::Missing));
        assert_eq!(reg.result(&lead.id, true).unwrap().unwrap().text, text);
        let requested = selected(&director, &lead, seq);
        assert!(reg.project_report(requested.clone()).is_err());
        assert!(reg.acknowledge_updates(requested).is_err());
    }
    assert!(
        reg.project_updates(ProjectUpdatesParams {
            director_id: director.id.clone()
        })
        .unwrap()
        .is_empty()
    );
    assert!(
        reg.lead_reply_history(LeadRepliesParams {
            root_id: director.id.clone(),
            lead_id: lead.id.clone(),
            before: None
        })
        .unwrap()
        .replies
        .is_empty()
    );
    assert!(reg.new_lead_replies(&director.id).unwrap().is_empty());
    let pending = reg.pending_deliveries().unwrap();
    assert_eq!(
        pending.iter().map(|d| d.text.as_str()).collect::<Vec<_>>(),
        ["", " \t\n"]
    );
    assert!(
        pending
            .iter()
            .all(|d| d.parent_id.as_ref() == Some(&director.id))
    );
}

#[test]
fn additive_reopen_keeps_legacy_cutoff_but_never_backfills_a_report() {
    let (dir, reg) = temp_registry();
    let director = director_record("director".into());
    reg.insert_agent(&director).unwrap();
    let lead = project_lead(&reg, &director, "lead");
    let legacy = |seq| {
        let mut s = witnessed(
            &reg,
            &lead,
            seq,
            ReportOutcome::Complete,
            "Outcome: complete\nOld format-like text",
        );
        s.report = None;
        reg.settle(&lead, 1, seq, Timestamp(seq), s, None).unwrap();
    };
    legacy(1);
    legacy(2);
    let prior = observed(&lead, 1, 1).delivery_id;
    reg.exec(
        "INSERT INTO project_update_checkpoints(director_id,lead_id,delivery_id) VALUES (?1,?2,?3)",
        params![director.id.0, lead.id.0, prior.0],
    )
    .unwrap();
    reg.exec("DROP TABLE project_report_receipts", []).unwrap();
    drop(reg);
    let reg = Registry::open(&dir.path().join("demi.db")).unwrap();
    let params = ProjectUpdatesParams {
        director_id: director.id.clone(),
    };
    assert!(reg.project_updates(params.clone()).unwrap().is_empty());
    // The same settlement ID cannot be replayed to attach a newer receipt.
    settle_complete_for_test(&reg, &lead, 2, "Replay");
    assert!(reg.project_updates(params.clone()).unwrap().is_empty());
    assert!(
        reg.acknowledge_updates(selected(&director, &lead, 2))
            .is_err()
    );
    settle_complete_for_test(&reg, &lead, 3, "First verified report");
    let row = &reg.project_updates(params).unwrap()[0];
    assert_eq!(row.latest, observed(&lead, 1, 3).delivery_id);
    assert_eq!(row.checkpoint.as_ref(), Some(&prior));
}
