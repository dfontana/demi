use super::*;
use crate::daemon::test_support::{director_record, record as worker, settle, temp_registry};
use crate::registry::AgentRecord;
use demi_protocol::delivery::TurnStatus::{Aborted, Done, Error, Interrupted, RateLimited};

fn root(reg: &Registry, name: &str) -> AgentRecord {
    let root = director_record(AgentId(name.into()));
    reg.insert_agent(&root).unwrap();
    root
}

fn child(reg: &Registry, parent: &AgentRecord, name: &str) -> AgentRecord {
    let mut child = worker(AgentId(name.into()));
    child.parent_id = Some(parent.id.clone());
    child.spec.parent_id = child.parent_id.clone();
    child.depth = parent.depth + 1;
    reg.insert_agent(&child).unwrap();
    child
}

fn page(
    reg: &Registry,
    root: &AgentRecord,
    lead: &AgentRecord,
    before: Option<DeliveryId>,
) -> Result<LeadReplyPage> {
    reg.lead_replies(LeadRepliesParams {
        root_id: root.id.clone(),
        lead_id: lead.id.clone(),
        before,
    })
}

fn mark(
    reg: &Registry,
    root: &AgentRecord,
    lead: &AgentRecord,
    ids: Vec<DeliveryId>,
) -> Result<bool> {
    reg.see_lead_replies(&SeeLeadRepliesParams {
        root_id: root.id.clone(),
        lead_id: lead.id.clone(),
        ids,
    })
}

#[test]
fn new_and_unseen_reads_are_scoped_and_never_claimed() {
    let (dir, reg) = temp_registry();
    let director = root(&reg, "D");
    let atlas = child(&reg, &director, "Atlas");
    let fixture = child(&reg, &atlas, "fixture");
    let peer = root(&reg, "P");
    let beacon = child(&reg, &peer, "Beacon");
    settle(&reg, &atlas, 1, Done, "one");
    for (seq, status) in [(2, Error), (3, Aborted), (4, RateLimited), (5, Interrupted)] {
        settle(&reg, &atlas, seq, status, "not a completed reply");
    }
    let mut stale_fixture = fixture.clone();
    stale_fixture.parent_id = Some(director.id.clone());
    settle(&reg, &stale_fixture, 1, Done, "not an immediate lead");
    settle(&reg, &atlas, 6, Done, " \n\t");
    settle(&reg, &atlas, 7, Done, "seven");
    settle(&reg, &beacon, 1, Done, "peer's reply");

    assert_eq!(
        reg.new_lead_replies(&director.id).unwrap().as_slice(),
        std::slice::from_ref(&atlas.id)
    );
    assert_eq!(
        reg.new_lead_replies(&peer.id).unwrap().as_slice(),
        std::slice::from_ref(&beacon.id)
    );
    assert!(reg.new_lead_replies(&atlas.id).is_err());
    assert!(page(&reg, &director, &fixture, None).is_err());
    assert!(page(&reg, &director, &beacon, None).is_err());
    let pending = reg.pending_deliveries().unwrap();
    assert_eq!(pending.len(), 9);
    let unread = page(&reg, &director, &atlas, None).unwrap();
    assert_eq!(
        unread
            .replies
            .iter()
            .map(|r| (r.result.turn, r.result.text.as_str()))
            .collect::<Vec<_>>(),
        [(7, "seven"), (1, "one")]
    );
    assert_eq!(page(&reg, &director, &atlas, None).unwrap(), unread);
    let newest = unread.replies[0].id.clone();
    let oldest = unread.replies[1].id.clone();
    let peer_id = page(&reg, &peer, &beacon, None)
        .unwrap()
        .replies
        .remove(0)
        .id;
    assert!(
        mark(
            &reg,
            &director,
            &atlas,
            vec![newest.clone(), peer_id.clone()]
        )
        .is_err()
    );
    assert_eq!(page(&reg, &director, &atlas, None).unwrap(), unread);
    assert!(page(&reg, &director, &atlas, Some(peer_id.clone())).is_err());

    assert!(
        reg.all_in_live_lead_lane(&director.id, &atlas.id, &[newest.clone(), oldest.clone()])
            .unwrap()
    );
    assert!(
        !reg.all_in_live_lead_lane(&director.id, &atlas.id, &[newest.clone(), peer_id])
            .unwrap()
    );
    assert!(
        !reg.all_in_live_lead_lane(&director.id, &atlas.id, &[])
            .unwrap()
    );
    for changed in [true, false] {
        assert_eq!(
            mark(&reg, &director, &atlas, vec![newest.clone()]).unwrap(),
            changed
        );
    }
    assert!(
        reg.all_in_live_lead_lane(&director.id, &atlas.id, std::slice::from_ref(&newest))
            .unwrap()
    );
    settle(&reg, &atlas, 7, Done, "same settlement replay");
    assert_eq!(reg.pending_deliveries().unwrap(), pending);
    // Director delivery and wait consumption do not clear owner attention.
    reg.delivery_state(
        std::slice::from_ref(&oldest),
        crate::registry::DeliveryState::Claimed,
    )
    .unwrap();
    reg.delivery_state(&[newest], crate::registry::DeliveryState::Delivered)
        .unwrap();
    let pending_after_delivery = reg.pending_deliveries().unwrap();
    assert_eq!(pending_after_delivery.len(), pending.len() - 2);
    drop(reg);
    let reg = Registry::open(&dir.path().join("demi.db")).unwrap();
    assert_eq!(
        reg.new_lead_replies(&director.id).unwrap().as_slice(),
        std::slice::from_ref(&atlas.id)
    );
    assert_eq!(
        page(&reg, &director, &atlas, None).unwrap().replies,
        [unread.replies[1].clone()]
    );
    mark(&reg, &director, &atlas, vec![oldest]).unwrap();
    assert!(reg.new_lead_replies(&director.id).unwrap().is_empty());
    assert!(
        page(&reg, &director, &atlas, None)
            .unwrap()
            .replies
            .is_empty()
    );
    assert_eq!(reg.pending_deliveries().unwrap(), pending_after_delivery);
}

#[test]
fn unseen_paging_is_bounded_and_marked_cursor_keeps_its_boundary() {
    let (_dir, reg) = temp_registry();
    let director = root(&reg, "D");
    let atlas = child(&reg, &director, "Atlas");
    for seq in 1..=MAX_LEAD_REPLY_BATCH as u64 + 2 {
        settle(&reg, &atlas, seq, Done, "response");
    }
    let newest = page(&reg, &director, &atlas, None).unwrap();
    assert_eq!(newest.replies.len(), MAX_LEAD_REPLY_BATCH);
    assert_eq!(
        newest.replies[0].result.turn,
        MAX_LEAD_REPLY_BATCH as u32 + 2
    );
    let before = newest.older_before.unwrap();
    assert_eq!(newest.replies.last().unwrap().id, before);
    assert!(
        mark(
            &reg,
            &director,
            &atlas,
            vec![before.clone(); MAX_LEAD_REPLY_BATCH + 1]
        )
        .is_err()
    );
    assert!(
        page(&reg, &director, &atlas, None)
            .unwrap()
            .replies
            .iter()
            .any(|r| r.id == before)
    );
    mark(&reg, &director, &atlas, vec![before.clone()]).unwrap();
    let older = page(&reg, &director, &atlas, Some(before)).unwrap();
    assert_eq!(
        older
            .replies
            .iter()
            .map(|r| r.result.turn)
            .collect::<Vec<_>>(),
        [2, 1]
    );
    assert!(older.older_before.is_none());
}

#[test]
fn replaced_roots_and_removed_leads_cannot_inherit_read_receipts_or_cursors() {
    let (_dir, reg) = temp_registry();
    let old = root(&reg, "D");
    let atlas = child(&reg, &old, "Atlas");
    settle(&reg, &atlas, 1, Done, "old root");
    let old_id = page(&reg, &old, &atlas, None).unwrap().replies.remove(0).id;
    let next = director_record(AgentId("N".into()));
    reg.replace_director(&old.id, &next, None, None).unwrap();
    // Canonical recipient was retargeted, historical read-model membership was not.
    assert_eq!(
        reg.pending_deliveries().unwrap()[0].parent_id.as_ref(),
        Some(&next.id)
    );
    assert!(reg.new_lead_replies(&old.id).is_err());
    assert!(reg.new_lead_replies(&next.id).unwrap().is_empty());
    assert!(page(&reg, &old, &atlas, None).is_err());
    assert!(page(&reg, &next, &atlas, None).unwrap().replies.is_empty());
    assert!(mark(&reg, &next, &atlas, vec![old_id.clone()]).is_err());
    for root in [&old, &next] {
        assert!(
            !reg.all_in_live_lead_lane(&root.id, &atlas.id, std::slice::from_ref(&old_id))
                .unwrap()
        );
    }
    assert!(page(&reg, &next, &atlas, Some(old_id)).is_err());
    // An actor can take this old AgentRecord just before director replacement.
    // The new settlement belongs to Atlas under its now-registered root, while
    // canonical routing retains the destination from the actor's old snapshot.
    settle(&reg, &atlas, 2, Done, "new root");
    let page_before_removal = page(&reg, &next, &atlas, None).unwrap();
    assert_eq!(page_before_removal.replies.len(), 1);
    let reply = &page_before_removal.replies[0];
    assert_eq!(reply.result.text, "new root");
    let pending = reg.pending_deliveries().unwrap();
    assert_eq!(pending[1].parent_id.as_ref(), Some(&old.id));
    assert_eq!(pending[1].id, reply.id);
    assert!(
        !reg.all_in_live_lead_lane(&next.id, &atlas.id, std::slice::from_ref(&reply.id))
            .unwrap()
    );
    reg.remove_agent(&atlas.id).unwrap();
    assert!(reg.new_lead_replies(&next.id).unwrap().is_empty());
    assert!(page(&reg, &next, &atlas, None).is_err());
    assert!(mark(&reg, &next, &atlas, vec![reply.id.clone()]).is_err());
    let rows: u32 = reg
        .with(|c| c.query_row("SELECT COUNT(*) FROM lead_replies", [], |r| r.get(0)))
        .unwrap();
    assert_eq!(rows, 0);
}

#[test]
fn legacy_history_is_not_relabelled_or_counted_as_new_on_upgrade() {
    let (dir, reg) = temp_registry();
    let director = root(&reg, "D");
    let atlas = child(&reg, &director, "Atlas");
    settle(&reg, &atlas, 1, Done, "pre-upgrade");
    reg.with(|c| c.execute_batch("DROP TABLE lead_replies"))
        .unwrap();
    drop(reg);
    let reg = Registry::open(&dir.path().join("demi.db")).unwrap();
    assert_eq!(
        reg.result(&atlas.id, false).unwrap().unwrap().text,
        "pre-upgrade"
    );
    settle(&reg, &atlas, 1, Done, "duplicate of pre-upgrade settlement");
    assert!(reg.new_lead_replies(&director.id).unwrap().is_empty());
    assert!(
        !reg.all_in_live_lead_lane(
            &director.id,
            &atlas.id,
            &[reg.pending_deliveries().unwrap().remove(0).id]
        )
        .unwrap()
    );
    settle(&reg, &atlas, 2, Done, "tracked");
    let page = page(&reg, &director, &atlas, None).unwrap();
    assert_eq!(page.replies.len(), 1);
    assert_eq!(page.replies[0].result.turn, 2);
    assert!(page.older_before.is_none());
}
