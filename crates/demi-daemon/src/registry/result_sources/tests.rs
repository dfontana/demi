use super::*;
use crate::daemon::test_support::{director_record, record as worker, temp_registry};
use crate::registry::AgentRecord;
use demi_adapters::driver::Settlement;
use demi_protocol::chat::{ChatBlockKey, ChatBlockKind, ChatStateParams, SetChatBlockSeenParams};
use demi_protocol::delivery::TurnStatus;
use demi_protocol::ids::Timestamp;

fn child(reg: &Registry, parent: &AgentRecord, id: &str) -> AgentRecord {
    let mut row = worker(AgentId(id.into()));
    row.parent_id = Some(parent.id.clone());
    row.spec.parent_id = row.parent_id.clone();
    row.depth = parent.depth + 1;
    reg.insert_agent(&row).unwrap();
    row
}

fn pending_id(reg: &Registry, child: &AgentRecord, turn: u32) -> DeliveryId {
    reg.pending_deliveries()
        .unwrap()
        .into_iter()
        .find(|delivery| delivery.worker_id == child.id && delivery.turn == turn)
        .expect("settlement remains pending")
        .id
}

fn settle(
    reg: &Registry,
    child: &AgentRecord,
    seq: u64,
    text: &str,
    source_message_id: Option<&str>,
) {
    reg.settle(
        child,
        1,
        seq,
        Timestamp(seq),
        Settlement {
            source_message_id: source_message_id.map(str::to_owned),
            text: text.to_owned(),
            status: TurnStatus::Done,
            error: None,
            usage: None,
            report: None,
        },
        None,
    )
    .unwrap();
}

#[test]
fn only_a_new_canonical_child_settlement_on_a_frozen_two_edge_lane_qualifies() {
    let (_dir, reg) = temp_registry();
    let root = director_record("root".into());
    reg.insert_agent(&root).unwrap();
    let lead = child(&reg, &root, "lead");
    let nested = child(&reg, &lead, "nested");
    let deep = child(&reg, &nested, "deep");

    settle(&reg, &deep, 1, "deeper canonical", Some("deep-assistant-1"));
    let deep_delivery = pending_id(&reg, &deep, 1);
    assert!(
        reg.exact_live_child_result(&nested.id, &deep.id, &deep_delivery)
            .unwrap()
    );

    settle(&reg, &nested, 1, "canonical", Some("assistant-1"));
    assert!(reg.new_lead_replies(&root.id).unwrap().is_empty());
    let delivery = pending_id(&reg, &nested, 1);
    assert!(
        reg.exact_live_child_result(&lead.id, &nested.id, &delivery)
            .unwrap()
    );
    assert!(
        !reg.exact_live_child_result(&root.id, &nested.id, &delivery)
            .unwrap()
    );
    assert!(
        !reg.exact_live_child_result(&lead.id, &deep.id, &delivery)
            .unwrap()
    );
    assert!(
        !reg.exact_live_child_result(&lead.id, &nested.id, &DeliveryId("other".into()))
            .unwrap()
    );

    // No source ID is a legacy/uncorrelated result, not evidence to backfill.
    settle(&reg, &nested, 2, "legacy", None);
    let legacy = pending_id(&reg, &nested, 2);
    assert!(
        !reg.exact_live_child_result(&lead.id, &nested.id, &legacy)
            .unwrap()
    );

    // A duplicate settlement carrying a source now cannot upgrade that delivery.
    settle(&reg, &nested, 2, "later input", Some("assistant-2"));
    assert!(
        !reg.exact_live_child_result(&lead.id, &nested.id, &legacy)
            .unwrap()
    );

    // The child record passed by the actor can carry a stale parent snapshot.
    // The delivery still routes by that snapshot, but the ledger must not
    // freeze it as provenance if it differs from the actual transactional edge.
    let mut stale = nested.clone();
    stale.parent_id = Some(root.id.clone());
    settle(&reg, &stale, 3, "stale edge", Some("assistant-3"));
    let stale_delivery = pending_id(&reg, &nested, 3);
    assert!(
        !reg.exact_live_child_result(&lead.id, &nested.id, &stale_delivery)
            .unwrap()
    );

    // Replacing the root changes the current lead edge; frozen evidence does
    // not follow the reparented lead or its retargeted delivery.
    settle(
        &reg,
        &nested,
        4,
        "before root replacement",
        Some("assistant-4"),
    );
    let before_replace = pending_id(&reg, &nested, 4);
    assert!(
        reg.exact_live_child_result(&lead.id, &nested.id, &before_replace)
            .unwrap()
    );
    let replacement = director_record("replacement".into());
    reg.replace_director(&root.id, &replacement, None, None)
        .unwrap();
    assert!(
        !reg.exact_live_child_result(&lead.id, &nested.id, &before_replace)
            .unwrap()
    );
    // The deeper parent/child edge itself did not change, but its frozen root
    // did; it must not acquire nested-result provenance under the replacement.
    assert!(
        !reg.exact_live_child_result(&nested.id, &deep.id, &deep_delivery)
            .unwrap()
    );
}

#[test]
fn reaping_a_child_removes_its_fact_route_and_edge_but_not_the_parents_fold() {
    let (_dir, reg) = temp_registry();
    let root = director_record("root".into());
    reg.insert_agent(&root).unwrap();
    let lead = child(&reg, &root, "lead");
    let nested = child(&reg, &lead, "nested");
    settle(&reg, &nested, 1, "canonical", Some("assistant-1"));
    let delivery = pending_id(&reg, &nested, 1);
    assert!(
        reg.exact_live_child_result(&lead.id, &nested.id, &delivery)
            .unwrap()
    );
    reg.with(|c| {
        // A nested witness never creates lead attention, and its two ID
        // columns cannot be separated even by a malformed write.
        let count: u32 = c.query_row("SELECT COUNT(*) FROM lead_reply_attention", [], |r| {
            r.get(0)
        })?;
        assert_eq!(count, 0);
        assert!(
            c.execute(
                "UPDATE turn_results SET source_parent_id=NULL WHERE id=?1",
                [&delivery.0]
            )
            .is_err()
        );
        Ok(())
    })
    .unwrap();
    let fold = ChatBlockKey {
        kind: ChatBlockKind::ChildTool,
        id: "wait-tool-nested".into(),
    };
    reg.set_chat_block_seen(&SetChatBlockSeenParams {
        id: lead.id.clone(),
        key: fold.clone(),
        seen: true,
        lead_receipt: None,
    })
    .unwrap();
    reg.remove_agent(&nested.id).unwrap();
    assert!(
        !reg.exact_live_child_result(&lead.id, &nested.id, &delivery)
            .unwrap()
    );
    assert!(reg.result(&nested.id, true).unwrap().is_none());
    assert!(reg.pending_deliveries().unwrap().is_empty());
    let counts: (u32, u32, u32) = reg
        .with(|c| {
            c.query_row(
                "SELECT (SELECT COUNT(*) FROM turn_results),
                (SELECT COUNT(*) FROM result_routes),
                (SELECT COUNT(*) FROM lead_reply_attention)",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
        })
        .unwrap();
    assert_eq!(counts, (0, 0, 0));
    assert_eq!(
        reg.chat_state(&ChatStateParams {
            id: lead.id,
            keys: vec![fold.clone()]
        })
        .unwrap()
        .blocks,
        [demi_protocol::chat::ChatBlockState {
            key: fold,
            seen: Some(true),
            link: None,
        }]
    );
}

#[test]
fn reusing_a_nested_source_never_creates_another_witness() {
    let (_dir, reg) = temp_registry();
    let root = director_record("root".into());
    reg.insert_agent(&root).unwrap();
    let lead = child(&reg, &root, "lead");
    let nested = child(&reg, &lead, "nested");
    settle(&reg, &nested, 1, "first", Some("assistant-1"));
    settle(&reg, &nested, 2, "second", Some("assistant-1"));
    let first = pending_id(&reg, &nested, 1);
    let second = pending_id(&reg, &nested, 2);
    assert!(
        reg.exact_live_child_result(&lead.id, &nested.id, &first)
            .unwrap()
    );
    assert!(
        !reg.exact_live_child_result(&lead.id, &nested.id, &second)
            .unwrap()
    );
}
