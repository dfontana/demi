use super::*;
use crate::daemon::test_support::{director_record, record, settle, temp_registry};
use demi_protocol::delivery::TurnStatus;

#[test]
fn ack_is_exact_monotonic_durable_and_non_consuming() {
    let (dir, reg) = temp_registry();
    let director = director_record("director".into());
    let mut lead = record("lead".into());
    let mut other = record("other".into());
    for child in [&mut lead, &mut other] {
        child.parent_id = Some(director.id.clone());
        child.spec.parent_id = child.parent_id.clone();
    }
    for row in [&director, &lead, &other] {
        reg.insert_agent(row).unwrap();
    }
    let params = ProjectUpdatesParams {
        director_id: director.id.clone(),
    };
    settle(&reg, &lead, 1, TurnStatus::Done, "observed lead result");
    settle(&reg, &other, 2, TurnStatus::Done, "other project result");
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
    settle(
        &reg,
        &lead,
        3,
        TurnStatus::Done,
        "new arrival before cutoff",
    );
    let pending = reg.pending_deliveries().unwrap();
    let new = reg.new_lead_replies(&director.id).unwrap();
    let ack = |observed| AckUpdatesParams {
        director_id: director.id.clone(),
        observed,
    };
    assert!(
        reg.acknowledge_updates(ack(vec![
            old.clone(),
            ObservedUpdate {
                lead_id: other.id.clone(),
                delivery_id: old.delivery_id.clone(),
            }
        ]))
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
