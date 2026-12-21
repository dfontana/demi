use super::*;
use crate::daemon::test_support::{director_record, record as worker, settle, temp_registry};
use crate::registry::AgentRecord;
use demi_adapters::driver::Settlement;
use demi_protocol::chat::{
    ChatBlockKey, ChatBlockKind, ChatState, ChatStateParams, SetChatBlockSeenParams,
};
use demi_protocol::delivery::TurnStatus::{Aborted, Done, Error, Interrupted, RateLimited};
use demi_protocol::ids::Timestamp;

fn settle_from_assistant(reg: &Registry, worker: &AgentRecord, seq: u64, text: &str) {
    reg.settle(
        worker,
        1,
        seq,
        Timestamp(seq),
        Settlement {
            source_message_id: Some(format!("assistant-{seq}")),
            status: Done,
            text: text.into(),
            error: None,
            usage: None,
            report: None,
        },
        None,
    )
    .unwrap();
}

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

fn chat(reg: &Registry, lead: &AgentRecord) -> Result<ChatState> {
    reg.chat_state(&ChatStateParams {
        id: lead.id.clone(),
        keys: vec![],
    })
}

fn mark(
    reg: &Registry,
    root: &AgentRecord,
    lead: &AgentRecord,
    ids: Vec<DeliveryId>,
) -> std::result::Result<bool, ChatWriteError> {
    reg.see_lead_replies(&SeeLeadRepliesParams {
        root_id: root.id.clone(),
        lead_id: lead.id.clone(),
        ids,
    })
}

fn history(
    reg: &Registry,
    root: &AgentRecord,
    lead: &AgentRecord,
    before: Option<DeliveryId>,
) -> Result<LeadReplyHistoryPage> {
    reg.lead_reply_history(LeadRepliesParams {
        root_id: root.id.clone(),
        lead_id: lead.id.clone(),
        before,
    })
}

fn settlement_key(id: &DeliveryId) -> ChatBlockKey {
    ChatBlockKey {
        kind: ChatBlockKind::Settlement,
        id: id.0.clone(),
    }
}

fn set_seen(
    reg: &Registry,
    lead: &AgentRecord,
    id: &DeliveryId,
    seen: bool,
) -> std::result::Result<bool, ChatWriteError> {
    reg.set_chat_block_seen(&SetChatBlockSeenParams {
        id: lead.id.clone(),
        key: settlement_key(id),
        lead_receipt: Some(id.clone()),
        seen,
    })
}

#[test]
fn history_paginates_all_replies_and_sets_exact_receipts_idempotently() {
    let (dir, reg) = temp_registry();
    let director = root(&reg, "D");
    let atlas = child(&reg, &director, "Atlas");
    let peer = root(&reg, "P");
    let beacon = child(&reg, &peer, "Beacon");
    for seq in 1..=MAX_LEAD_REPLY_BATCH as u64 + 2 {
        settle_from_assistant(&reg, &atlas, seq, "response");
    }
    settle(&reg, &beacon, 1, Done, "foreign response");

    let first = history(&reg, &director, &atlas, None).unwrap();
    assert_eq!(first.replies.len(), MAX_LEAD_REPLY_BATCH);
    assert!(first.replies.iter().all(|reply| !reply.seen));
    assert_eq!(
        first.replies[0].reply.result.turn,
        MAX_LEAD_REPLY_BATCH as u32 + 2
    );
    let older_before = first.older_before.clone().unwrap();
    assert_eq!(first.replies.last().unwrap().reply.id, older_before);

    let newest = first.replies[0].reply.id.clone();
    for seen in [true, false] {
        assert!(set_seen(&reg, &atlas, &newest, seen).unwrap());
        assert!(!set_seen(&reg, &atlas, &newest, seen).unwrap());
        let mut expected = first.clone();
        expected.replies[0].seen = seen;
        assert_eq!(history(&reg, &director, &atlas, None).unwrap(), expected);
    }

    let older = history(&reg, &director, &atlas, Some(older_before.clone())).unwrap();
    assert_eq!(
        older
            .replies
            .iter()
            .map(|reply| reply.reply.result.turn)
            .collect::<Vec<_>>(),
        [2, 1]
    );
    assert!(older.older_before.is_none());
    let foreign_id = history(&reg, &peer, &beacon, None).unwrap().replies[0]
        .reply
        .id
        .clone();
    let foreign = ChatStateParams {
        id: atlas.id.clone(),
        keys: vec![settlement_key(&foreign_id)],
    };
    let chat_before = reg.chat_state(&foreign).unwrap();
    assert!(set_seen(&reg, &atlas, &foreign_id, true).is_err());
    assert!(history(&reg, &director, &atlas, Some(foreign_id)).is_err());
    assert!(history(&reg, &peer, &atlas, None).is_err());
    assert_eq!(reg.chat_state(&foreign).unwrap(), chat_before);
    assert!(history(&reg, &director, &atlas, Some(DeliveryId("missing".into()))).is_err());

    // A seen cursor remains a usable history boundary on reopen.
    let older_seen = older.replies[0].reply.id.clone();
    mark(
        &reg,
        &director,
        &atlas,
        vec![older_seen.clone(), older_before.clone()],
    )
    .unwrap();
    drop(reg);
    let reg = Registry::open(&dir.path().join("demi.db")).unwrap();
    let reopened = history(&reg, &director, &atlas, None).unwrap();
    assert_eq!(reopened.older_before, Some(older_before.clone()));
    assert!(reopened.replies.last().unwrap().seen);
    assert_eq!(reopened.replies[0].reply.id, newest);
    assert!(!reopened.replies[0].seen);
    let older = history(&reg, &director, &atlas, Some(older_before)).unwrap();
    assert_eq!(older.replies[0].reply.id, older_seen);
    assert!(older.replies[0].seen);
    assert!(!older.replies[1].seen);
}

#[test]
fn empty_new_and_history_queries_do_not_walk_other_turns() {
    // Compare SQLite work, not wall-clock timing or plan-description strings.
    use rusqlite::StatementStatus::VmStep;
    let steps = |turns| {
        let (_dir, reg) = temp_registry();
        let old = root(&reg, "D");
        let lead = child(&reg, &old, "Atlas");
        for seq in 1..=turns {
            settle(&reg, &lead, seq, Done, "reply");
        }
        let new = reg
            .with(|c| {
                c.execute("UPDATE lead_reply_attention SET seen=1", [])?;
                let mut q = c.prepare(NEW_LEADS)?;
                assert!(!q.exists(params![old.id.0, to_json(&Role::Worker)])?);
                Ok(q.get_status(VmStep))
            })
            .unwrap();
        let next = director_record("next".into());
        reg.replace_director(&old.id, &next, None, None).unwrap();
        let history = reg
            .with(|c| {
                let mut q = history_query(c)?;
                assert!(!q.exists(params![
                    next.id.0,
                    lead.id.0,
                    i64::MAX,
                    MAX_LEAD_REPLY_BATCH as i64
                ])?);
                Ok(q.get_status(VmStep))
            })
            .unwrap();
        [new, history]
    };
    let [new, history] = steps(1);
    let [seen, retired] = steps(128);
    assert!(
        seen <= new * 2,
        "New scanned seen turns: {new} → {seen} steps"
    );
    assert!(
        retired <= history * 2,
        "history scanned the old lane: {history} → {retired} steps"
    );
}

#[test]
fn new_and_chat_reads_are_scoped_and_never_claimed() {
    let (dir, reg) = temp_registry();
    let director = root(&reg, "D");
    let atlas = child(&reg, &director, "Atlas");
    let fixture = child(&reg, &atlas, "fixture");
    let peer = root(&reg, "P");
    let beacon = child(&reg, &peer, "Beacon");
    settle_from_assistant(&reg, &atlas, 1, "one");
    for (seq, status) in [(2, Error), (3, Aborted), (4, RateLimited), (5, Interrupted)] {
        settle(&reg, &atlas, seq, status, "not a completed reply");
    }
    let mut stale_fixture = fixture.clone();
    stale_fixture.parent_id = Some(director.id.clone());
    settle(&reg, &stale_fixture, 1, Done, "not an immediate lead");
    settle(&reg, &atlas, 6, Done, " \n\t");
    settle_from_assistant(&reg, &atlas, 7, "seven");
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
    assert!(chat(&reg, &fixture).unwrap().lead.is_none());
    let beacon_lane = chat(&reg, &beacon).unwrap().lead.unwrap();
    assert_eq!(beacon_lane.root_id, peer.id);
    let peer_id = beacon_lane.recent[0].reply.id.clone();
    let pending = reg.pending_deliveries().unwrap();
    assert_eq!(pending.len(), 9);
    let atlas_lane = chat(&reg, &atlas).unwrap().lead.unwrap();
    assert_eq!(atlas_lane.root_id, director.id);
    assert_eq!(
        atlas_lane
            .recent
            .iter()
            .map(|item| (
                item.reply.result.turn,
                item.reply.result.text.as_str(),
                item.seen
            ))
            .collect::<Vec<_>>(),
        [(7, "seven", false), (1, "one", false)]
    );
    assert_eq!(chat(&reg, &atlas).unwrap().lead.unwrap(), atlas_lane);
    let newest = atlas_lane.recent[0].reply.id.clone();
    let oldest = atlas_lane.recent[1].reply.id.clone();
    assert!(
        mark(
            &reg,
            &director,
            &atlas,
            vec![newest.clone(), peer_id.clone()]
        )
        .is_err()
    );
    assert_eq!(chat(&reg, &atlas).unwrap().lead.unwrap(), atlas_lane);
    assert!(history(&reg, &director, &atlas, Some(peer_id.clone())).is_err());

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
    let mut expected = atlas_lane;
    expected.recent[0].seen = true;
    assert_eq!(chat(&reg, &atlas).unwrap().lead.unwrap(), expected);
    mark(&reg, &director, &atlas, vec![oldest]).unwrap();
    assert!(reg.new_lead_replies(&director.id).unwrap().is_empty());
    expected.recent[1].seen = true;
    assert_eq!(chat(&reg, &atlas).unwrap().lead.unwrap(), expected);
    assert_eq!(reg.pending_deliveries().unwrap(), pending_after_delivery);
}

#[test]
fn oversized_batch_does_not_mark_any_reply() {
    let (_dir, reg) = temp_registry();
    let director = root(&reg, "D");
    let atlas = child(&reg, &director, "Atlas");
    settle(&reg, &atlas, 1, Done, "response");
    let before = chat(&reg, &atlas).unwrap();
    let id = &before.lead.as_ref().unwrap().recent[0].reply.id;
    assert!(
        mark(
            &reg,
            &director,
            &atlas,
            vec![id.clone(); MAX_LEAD_REPLY_BATCH + 1]
        )
        .is_err()
    );
    assert_eq!(chat(&reg, &atlas).unwrap(), before);
}

#[test]
fn replaced_roots_and_removed_leads_cannot_inherit_read_receipts_or_cursors() {
    let (_dir, reg) = temp_registry();
    let old = root(&reg, "D");
    let atlas = child(&reg, &old, "Atlas");
    settle(&reg, &atlas, 1, Done, "old root");
    let old_id = chat(&reg, &atlas)
        .unwrap()
        .lead
        .unwrap()
        .recent
        .remove(0)
        .reply
        .id;
    let next = director_record(AgentId("N".into()));
    reg.replace_director(&old.id, &next, None, None).unwrap();
    // Canonical recipient was retargeted, historical read-model membership was not.
    assert_eq!(
        reg.pending_deliveries().unwrap()[0].parent_id.as_ref(),
        Some(&next.id)
    );
    assert!(reg.new_lead_replies(&old.id).is_err());
    assert!(reg.new_lead_replies(&next.id).unwrap().is_empty());
    assert!(history(&reg, &old, &atlas, None).is_err());
    let stale = ChatStateParams {
        id: atlas.id.clone(),
        keys: vec![settlement_key(&old_id)],
    };
    let before = reg.chat_state(&stale).unwrap();
    let lane = before.lead.as_ref().unwrap();
    assert_eq!(lane.root_id, next.id);
    assert!(before.blocks[0].link.is_none());
    assert!(lane.recent.is_empty());
    assert!(
        history(&reg, &next, &atlas, None)
            .unwrap()
            .replies
            .is_empty()
    );
    assert!(mark(&reg, &old, &atlas, vec![old_id.clone()]).is_err());
    assert!(mark(&reg, &next, &atlas, vec![old_id.clone()]).is_err());
    assert!(set_seen(&reg, &atlas, &old_id, true).is_err());
    assert_eq!(reg.chat_state(&stale).unwrap(), before);
    for root in [&old, &next] {
        assert!(
            !reg.all_in_live_lead_lane(&root.id, &atlas.id, std::slice::from_ref(&old_id))
                .unwrap()
        );
    }
    assert!(history(&reg, &next, &atlas, Some(old_id)).is_err());
    // An actor can take this old AgentRecord just before director replacement.
    // The new settlement belongs to Atlas under its now-registered root, while
    // canonical routing retains the destination from the actor's old snapshot.
    settle(&reg, &atlas, 2, Done, "new root");
    let lane = chat(&reg, &atlas).unwrap().lead.unwrap();
    assert_eq!(lane.recent.len(), 1);
    let reply = &lane.recent[0].reply;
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
    assert!(chat(&reg, &atlas).is_err());
    assert!(history(&reg, &next, &atlas, None).is_err());
    assert!(mark(&reg, &next, &atlas, vec![reply.id.clone()]).is_err());
    assert!(set_seen(&reg, &atlas, &reply.id, true).is_err());
    let rows: u32 = reg
        .with(|c| {
            c.query_row("SELECT COUNT(*) FROM lead_reply_attention", [], |r| {
                r.get(0)
            })
        })
        .unwrap();
    assert_eq!(rows, 0);
}

#[test]
fn missing_source_history_is_not_relabelled_or_counted_as_new_on_replay() {
    let (dir, reg) = temp_registry();
    let director = root(&reg, "D");
    // This turn predates the verified relationship. A duplicate settlement
    // after reparenting must not retroactively grant a source or attention.
    let mut atlas = worker("Atlas".into());
    reg.insert_agent(&atlas).unwrap();
    settle(&reg, &atlas, 1, Done, "unlinked");
    atlas.parent_id = Some(director.id.clone());
    reg.with(|c| {
        c.execute(
            "UPDATE agents SET parent_id=?1 WHERE id=?2",
            params![director.id.0, atlas.id.0],
        )
    })
    .unwrap();
    drop(reg);
    let reg = Registry::open(&dir.path().join("demi.db")).unwrap();
    assert_eq!(
        reg.result(&atlas.id, false).unwrap().unwrap().text,
        "unlinked"
    );
    settle(&reg, &atlas, 1, Done, "duplicate unlinked settlement");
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
    let page = history(&reg, &director, &atlas, None).unwrap();
    assert_eq!(page.replies.len(), 1);
    assert_eq!(page.replies[0].reply.result.turn, 2);
    assert!(page.older_before.is_none());
}
