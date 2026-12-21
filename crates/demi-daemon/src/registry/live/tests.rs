use super::*;
use crate::agent::queued_file_opening;
use crate::daemon::test_support::{lightweight_opening, record, scratch_daemon, settle};
use crate::registry::Transfer;
use crate::util::ulid;
use demi_protocol::agent::{Lifecycle, StopReason};
use demi_protocol::authority::{AuthorityFence, HandbackQuietParams};
use demi_protocol::delivery::TurnStatus;
use demi_protocol::project::ProjectRecoverHeldParams;

fn handback(reg: &Registry, id: &AgentId, live: bool) -> AgentId {
    let p = HandbackQuietParams {
        director_id: reg.require_agent(id).unwrap().parent_id.unwrap(),
        lead_id: id.clone(),
        expected_revision: 1,
        operation_id: ulid(),
    };
    let transfer = if live {
        Transfer::HandbackLive(&p)
    } else {
        Transfer::HandbackQuiet(&p)
    };
    assert!(reg.transfer_authority(&transfer, None).unwrap().1);
    p.director_id
}

#[test]
fn file_opening_without_settlement_keeps_history_private_across_handback() {
    for (live, caption, lifecycle) in [
        (true, "private caption", Lifecycle::Exited),
        (false, "", Lifecycle::Parked { auto: None }),
        (false, "", Lifecycle::Stopped(StopReason::User)),
        (true, "", Lifecycle::Running),
        (false, "private caption", Lifecycle::Running),
    ] {
        let (_temp, d) = scratch_daemon();
        let (id, _) = queued_file_opening(&d, caption);
        let reg = &d.reg;
        reg.clear_admission(&id, &Lifecycle::Running).unwrap();
        reg.insert_launch(&id, 1).unwrap();
        // A writer can echo the opening to history then exit 0 before settlement.
        reg.set_launch_exit(&id, 1, &serde_json::json!({"code":0}))
            .unwrap();
        reg.set_lifecycle(&id, &lifecycle).unwrap();
        if lifecycle == Lifecycle::Running {
            reg.insert_launch(&id, 2).unwrap(); // Promptless relaunch, now idle.
        }
        let mut child = record("child".into());
        child.depth = 2;
        child.parent_id = Some(id.clone());
        child.spec.parent_id.clone_from(&child.parent_id);
        reg.insert_agent(&child).unwrap();
        reg.insert_launch(&child.id, 1).unwrap();
        let director = handback(reg, &id, live);
        let path = d.cfg.paths.db();
        drop(d);
        let reg = Registry::open(&path).unwrap();
        assert!(reg.result(&id, false).unwrap().is_none());
        assert!(reg.protected_history(&id).unwrap());
        assert!(!reg.protected_history(&director).unwrap());
        assert!(!reg.protected_history(&child.id).unwrap());
        assert!(!reg.protected_work(&id).unwrap());
        assert!(!reg.accepts_private(&id, &id).unwrap());
        let marker: String = reg
            .with(|c| {
                c.query_row(
                    "SELECT value FROM meta WHERE key='schema_version'",
                    [],
                    |r| r.get(0),
                )
            })
            .unwrap();
        assert_eq!(marker, crate::registry::lightweight::SCHEMA_VERSION);
    }
}

#[test]
fn recovered_opening_is_not_proof_about_a_later_private_launch() {
    let (_temp, d) = scratch_daemon();
    let (id, _) = queued_file_opening(&d, "");
    let reg = &d.reg;
    assert!(
        reg.hold_opening(&id, &Lifecycle::Queued, &Lifecycle::Parked { auto: None })
            .unwrap()
    );
    reg.recover_human_held(&ProjectRecoverHeldParams {
        id: id.clone(),
        authority: AuthorityFence {
            lead_id: id.clone(),
            revision: 1,
        },
        expected_held_recovery: reg.held_batch_token(&id).unwrap().unwrap(),
    })
    .unwrap();
    assert!(!reg.protected_history(&id).unwrap(), "never launched");
    reg.insert_launch(&id, 1).unwrap();
    reg.set_lifecycle(&id, &Lifecycle::Running).unwrap();
    let director = handback(reg, &id, false);
    assert!(reg.protected_history(&id).unwrap());
    // The raw history fence must not suppress a new delegated result.
    let lead = reg.require_agent(&id).unwrap();
    settle(reg, &lead, 9, TurnStatus::Done, "public result");
    let result = reg
        .result_visible(&id, true, Some(&director))
        .unwrap()
        .unwrap();
    assert_eq!(result.text, "public result");
    assert!(reg.protected_history(&id).unwrap());
}

#[test]
fn text_only_receipt_and_clean_exit_do_not_imply_file_history() {
    let (_temp, d) = scratch_daemon();
    let (lead, _) = lightweight_opening(&d, "ordinary", "files: caption");
    d.reg.clear_admission(&lead.id, &Lifecycle::Exited).unwrap();
    d.reg.insert_launch(&lead.id, 1).unwrap();
    handback(&d.reg, &lead.id, true);
    assert!(!d.reg.protected_history(&lead.id).unwrap());
}
