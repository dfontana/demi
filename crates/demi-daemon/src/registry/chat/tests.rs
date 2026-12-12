use super::*;
use crate::daemon::test_support::{director_record, record, temp_registry};
use crate::registry::AgentRecord;
use demi_adapters::driver::Settlement;
use demi_protocol::chat::{
    ChatBlockKind, ChatStateParams, SetChatBlockSeenParams, SetChatPresentationParams,
};
use demi_protocol::delivery::TurnStatus;
use demi_protocol::ids::Timestamp;
use demi_protocol::project::{LeadRepliesParams, SeeLeadRepliesParams};

fn root(reg: &Registry, id: &str) -> AgentRecord {
    let root = director_record(AgentId(id.into()));
    reg.insert_agent(&root).unwrap();
    root
}

fn child(reg: &Registry, parent: &AgentRecord, id: &str) -> AgentRecord {
    let mut child = record(AgentId(id.into()));
    child.parent_id = Some(parent.id.clone());
    child.spec.parent_id = child.parent_id.clone();
    child.depth = 1;
    reg.insert_agent(&child).unwrap();
    child
}

fn settle(reg: &Registry, worker: &AgentRecord, seq: u64, source: Option<&str>) {
    reg.settle(
        worker,
        1,
        seq,
        Timestamp(seq),
        Settlement {
            source_message_id: source.map(str::to_owned),
            text: format!("reply {seq}"),
            status: TurnStatus::Done,
            error: None,
            usage: None,
        },
        None,
    )
    .unwrap();
}

fn assistant(id: &str) -> ChatBlockKey {
    ChatBlockKey {
        kind: ChatBlockKind::Assistant,
        id: id.into(),
    }
}

fn settlement(id: &DeliveryId) -> ChatBlockKey {
    ChatBlockKey {
        kind: ChatBlockKind::Settlement,
        id: id.0.clone(),
    }
}

fn state(reg: &Registry, id: &AgentId, keys: Vec<ChatBlockKey>) -> ChatState {
    reg.chat_state(&ChatStateParams {
        id: id.clone(),
        keys,
    })
    .unwrap()
}

#[test]
fn state_distinguishes_never_touched_from_explicit_unread_and_persists_alias_receipt() {
    let (dir, reg) = temp_registry();
    let director = root(&reg, "director");
    let lead = child(&reg, &director, "lead");
    settle(&reg, &lead, 1, Some("assistant-message"));
    let delivery = reg.pending_deliveries().unwrap()[0].id.clone();
    let assistant = assistant("assistant-message");
    let settlement = settlement(&delivery);
    let untouched = ChatBlockKey {
        kind: ChatBlockKind::User,
        id: "user-message".into(),
    };

    let initial = state(
        &reg,
        &lead.id,
        vec![assistant.clone(), settlement.clone(), untouched.clone()],
    );
    assert!(!initial.all_activity);
    assert!(initial.read.is_empty());
    assert!(
        initial.unread.is_empty(),
        "never-touched is neither read nor unread"
    );
    let lead_state = initial.lead.unwrap();
    assert_eq!(lead_state.root_id, director.id);
    assert_eq!(lead_state.replies.len(), 1);
    assert_eq!(lead_state.recent.len(), 1);
    assert_eq!(lead_state.replies[0].reply.id, delivery);
    assert!(!lead_state.replies[0].seen);

    assert!(
        reg.set_chat_block_seen(&SetChatBlockSeenParams {
            id: lead.id.clone(),
            key: assistant.clone(),
            seen: true,
            lead_receipt: None,
        })
        .unwrap()
    );
    assert!(
        !reg.set_chat_block_seen(&SetChatBlockSeenParams {
            id: lead.id.clone(),
            key: settlement.clone(),
            seen: true,
            lead_receipt: Some(delivery.clone()),
        })
        .unwrap(),
        "the settlement and assistant aliases are the same explicit receipt"
    );
    let stored: Vec<(String, String)> = reg
        .with(|c| {
            c.prepare("SELECT kind, block_id FROM chat_blocks")?
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect()
        })
        .unwrap();
    assert_eq!(stored, [("settlement".into(), delivery.0.clone())]);
    let read = state(&reg, &lead.id, vec![assistant.clone(), settlement.clone()]);
    assert_eq!(read.read, [assistant.clone(), settlement.clone()]);
    assert!(read.unread.is_empty());
    let lead_state = read.lead.unwrap();
    assert!(lead_state.replies[0].seen);
    assert!(lead_state.recent[0].seen);
    assert!(
        !reg.see_lead_replies(&SeeLeadRepliesParams {
            root_id: director.id.clone(),
            lead_id: lead.id.clone(),
            ids: vec![delivery.clone()],
        })
        .unwrap(),
        "already read receipt is idempotent"
    );

    assert!(
        reg.set_chat_block_seen(&SetChatBlockSeenParams {
            id: lead.id.clone(),
            key: assistant.clone(),
            seen: false,
            lead_receipt: None,
        })
        .unwrap()
    );
    let unread = state(&reg, &lead.id, vec![assistant.clone(), settlement.clone()]);
    assert!(unread.read.is_empty());
    assert_eq!(unread.unread, [assistant.clone(), settlement.clone()]);
    let lead_state = unread.lead.unwrap();
    assert!(!lead_state.replies[0].seen);
    assert!(!lead_state.recent[0].seen);
    assert!(
        !reg.see_lead_replies(&SeeLeadRepliesParams {
            root_id: director.id.clone(),
            lead_id: lead.id.clone(),
            ids: vec![delivery.clone()],
        })
        .unwrap(),
        "stale automatic receipt cannot override explicit unread"
    );
    let history = reg
        .lead_reply_history(LeadRepliesParams {
            root_id: director.id.clone(),
            lead_id: lead.id.clone(),
            before: None,
        })
        .unwrap();
    assert!(!history.replies[0].seen);
    assert_eq!(reg.pending_deliveries().unwrap().len(), 1);

    assert!(
        reg.set_chat_presentation(&SetChatPresentationParams {
            id: lead.id.clone(),
            all_activity: true,
        })
        .unwrap()
    );
    assert!(
        !reg.set_chat_presentation(&SetChatPresentationParams {
            id: lead.id.clone(),
            all_activity: true,
        })
        .unwrap()
    );
    drop(reg);

    let reg = Registry::open(&dir.path().join("demi.db")).unwrap();
    let reopened = state(&reg, &lead.id, vec![assistant.clone(), settlement.clone()]);
    assert!(reopened.all_activity);
    assert_eq!(reopened.unread, [assistant, settlement]);
    assert!(!reopened.lead.unwrap().recent[0].seen);
}

#[test]
fn state_rejects_unbounded_or_blank_keys() {
    let (_dir, reg) = temp_registry();
    let director = root(&reg, "director");
    assert!(
        reg.chat_state(&ChatStateParams {
            id: director.id.clone(),
            keys: (0..=MAX_CHAT_KEYS)
                .map(|n| assistant(&n.to_string()))
                .collect(),
        })
        .is_err()
    );
    for id in [
        " \n".to_owned(),
        "x".repeat(demi_protocol::chat::MAX_CHAT_KEY_ID_BYTES + 1),
    ] {
        assert!(
            reg.chat_state(&ChatStateParams {
                id: director.id.clone(),
                keys: vec![assistant(&id)],
            })
            .is_err()
        );
    }
}

#[test]
fn receipt_only_automatic_reads_do_not_fold_and_legacy_batch_still_works() {
    let (_dir, reg) = temp_registry();
    let director = root(&reg, "director");
    let lead = child(&reg, &director, "lead");
    settle(&reg, &lead, 1, Some("assistant-message"));
    let delivery = reg.pending_deliveries().unwrap()[0].id.clone();

    assert!(
        reg.see_lead_replies(&SeeLeadRepliesParams {
            root_id: director.id.clone(),
            lead_id: lead.id.clone(),
            ids: vec![delivery.clone()],
        })
        .unwrap()
    );
    let state = state(&reg, &lead.id, vec![assistant("assistant-message")]);
    assert!(state.read.is_empty());
    assert!(
        state.unread.is_empty(),
        "passive receipt is not an explicit fold"
    );
    assert!(state.lead.unwrap().recent[0].seen);

    // Without an explicit chat unread, the old automatic receipt path remains
    // effective and keeps its existing idempotent return value.
    assert!(
        !reg.see_lead_replies(&SeeLeadRepliesParams {
            root_id: director.id.clone(),
            lead_id: lead.id.clone(),
            ids: vec![delivery],
        })
        .unwrap()
    );
}

#[test]
fn assistant_unread_before_settlement_blocks_automatic_receipt_and_resolves_alias() {
    let (_dir, reg) = temp_registry();
    let director = root(&reg, "director");
    let lead = child(&reg, &director, "lead");
    let key = assistant("assistant-message");
    assert!(
        reg.set_chat_block_seen(&SetChatBlockSeenParams {
            id: lead.id.clone(),
            key: key.clone(),
            seen: false,
            lead_receipt: None,
        })
        .unwrap()
    );
    settle(&reg, &lead, 1, Some(&key.id));
    let delivery = reg.pending_deliveries().unwrap()[0].id.clone();
    let alias = settlement(&delivery);
    assert!(
        !reg.see_lead_replies(&SeeLeadRepliesParams {
            root_id: director.id.clone(),
            lead_id: lead.id.clone(),
            ids: vec![delivery.clone()],
        })
        .unwrap()
    );
    let before = state(
        &reg,
        &lead.id,
        vec![alias.clone(), key.clone(), alias.clone()],
    );
    assert_eq!(before.unread, [alias.clone(), key.clone()]);
    let before = before.lead.unwrap();
    assert_eq!(before.replies.len(), 1);
    assert_eq!(before.replies[0].reply.id, delivery);
    assert!(!before.replies[0].seen);

    assert!(
        reg.set_chat_block_seen(&SetChatBlockSeenParams {
            id: lead.id.clone(),
            key: alias.clone(),
            seen: true,
            lead_receipt: Some(delivery),
        })
        .unwrap()
    );
    let has_raw_assistant: bool = reg
        .with(|c| {
            c.query_row(
                "SELECT EXISTS(SELECT 1 FROM chat_blocks WHERE kind='assistant')",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert!(
        !has_raw_assistant,
        "an exact receipt subsumes a pre-settlement local key"
    );
    let after = state(&reg, &lead.id, vec![key.clone(), alias.clone()]);
    assert_eq!(after.read, [key, alias]);
    assert!(after.lead.unwrap().replies[0].seen);
}

#[test]
fn retiring_a_director_preserves_local_folds_but_never_links_a_reused_source() {
    let (_dir, reg) = temp_registry();
    let old = root(&reg, "old");
    let lead = child(&reg, &old, "lead");
    let source = assistant("reused");
    settle(&reg, &lead, 1, Some(&source.id));
    let old_result = DeliveryId(format!("{}/1/1", lead.id));
    let old_key = settlement(&old_result);
    assert!(
        reg.set_chat_block_seen(&SetChatBlockSeenParams {
            id: lead.id.clone(),
            key: source.clone(),
            seen: true,
            lead_receipt: None,
        })
        .unwrap()
    );

    let next = director_record(AgentId("new".into()));
    reg.replace_director(&old.id, &next, None, None).unwrap();
    reg.remove_agent(&old.id).unwrap();
    let after = state(&reg, &lead.id, vec![source.clone(), old_key.clone()]);
    assert_eq!(after.read, [source.clone(), old_key.clone()]);
    let lane = after.lead.unwrap();
    assert_eq!(lane.root_id, next.id);
    assert!(lane.replies.is_empty() && lane.recent.is_empty());

    // The old result is no longer a live lead reply, but its source still
    // disqualifies any assistant alias from inheriting a fold in the new lane.
    settle(&reg, &lead, 2, Some(&source.id));
    let new_result = DeliveryId(format!("{}/1/2", lead.id));
    let new_key = settlement(&new_result);
    assert!(
        reg.set_chat_block_seen(&SetChatBlockSeenParams {
            id: lead.id.clone(),
            key: source.clone(),
            seen: true,
            lead_receipt: Some(new_result.clone()),
        })
        .is_err()
    );
    let after = state(
        &reg,
        &lead.id,
        vec![source.clone(), old_key.clone(), new_key],
    );
    assert_eq!(after.read, [old_key]);
    let lane = after.lead.unwrap();
    assert_eq!(lane.replies.len(), 1);
    assert_eq!(lane.replies[0].reply.id, new_result);
    assert!(!lane.replies[0].seen);
    let source_only = state(&reg, &lead.id, vec![source]);
    assert!(source_only.lead.unwrap().replies.is_empty());
}

#[test]
fn invalid_explicit_receipt_rolls_back_the_chat_block_change() {
    let (_dir, reg) = temp_registry();
    let director = root(&reg, "director");
    let lead = child(&reg, &director, "lead");
    let other_lead = child(&reg, &director, "other-lead");
    settle(&reg, &lead, 1, Some("assistant-message"));
    settle(&reg, &other_lead, 1, Some("foreign-message"));
    let deliveries = reg.pending_deliveries().unwrap();
    let own_delivery = deliveries
        .iter()
        .find(|delivery| delivery.worker_id == lead.id)
        .unwrap()
        .id
        .clone();
    let foreign_delivery = deliveries
        .iter()
        .find(|delivery| delivery.worker_id == other_lead.id)
        .unwrap()
        .id
        .clone();

    for (key, id, error) in [
        (
            assistant("assistant-message"),
            foreign_delivery,
            "lead receipt is unavailable in the selected agent's live lane",
        ),
        (
            assistant("other-message"),
            own_delivery.clone(),
            "lead receipt does not match the chat block key",
        ),
        (
            settlement(&DeliveryId("other-delivery".into())),
            own_delivery.clone(),
            "lead receipt does not match the chat block key",
        ),
    ] {
        assert_eq!(
            reg.set_chat_block_seen(&SetChatBlockSeenParams {
                id: lead.id.clone(),
                key,
                seen: true,
                lead_receipt: Some(id),
            })
            .unwrap_err(),
            error,
        );
    }
    let after = state(
        &reg,
        &lead.id,
        vec![assistant("assistant-message"), settlement(&own_delivery)],
    );
    assert!(after.read.is_empty());
    assert!(after.unread.is_empty());
    assert!(!after.lead.unwrap().recent[0].seen);
}

#[test]
fn exact_matches_and_recent_fallback_are_bounded_and_ambiguous_ids_do_not_link() {
    let (_dir, reg) = temp_registry();
    let director = root(&reg, "director");
    let lead = child(&reg, &director, "lead");
    for seq in 1..=(MAX_CHAT_RECENT_LEAD_REPLIES as u64 + 2) {
        settle(&reg, &lead, seq, Some(&format!("source-{seq}")));
    }
    let page = state(&reg, &lead.id, vec![assistant("source-1")]);
    let lead_state = page.lead.unwrap();
    assert_eq!(lead_state.replies.len(), 1);
    assert_eq!(
        lead_state.replies[0]
            .reply
            .result
            .source_message_id
            .as_deref(),
        Some("source-1")
    );
    assert_eq!(lead_state.recent.len(), MAX_CHAT_RECENT_LEAD_REPLIES);
    assert_eq!(
        lead_state.recent[0].reply.result.turn,
        MAX_CHAT_RECENT_LEAD_REPLIES as u32 + 2
    );

    settle(
        &reg,
        &lead,
        MAX_CHAT_RECENT_LEAD_REPLIES as u64 + 3,
        Some("duplicate"),
    );
    settle(
        &reg,
        &lead,
        MAX_CHAT_RECENT_LEAD_REPLIES as u64 + 4,
        Some("duplicate"),
    );
    let duplicate = state(&reg, &lead.id, vec![assistant("duplicate")]);
    let lead_state = duplicate.lead.unwrap();
    assert!(
        lead_state.replies.is_empty(),
        "ambiguous source IDs are not linked"
    );
    assert_eq!(
        lead_state
            .recent
            .iter()
            .filter(|item| item.reply.result.source_message_id.as_deref() == Some("duplicate"))
            .count(),
        2
    );
    let duplicate_deliveries = lead_state
        .recent
        .iter()
        .filter(|item| item.reply.result.source_message_id.as_deref() == Some("duplicate"))
        .map(|item| item.reply.id.clone())
        .collect::<Vec<_>>();
    assert!(
        reg.set_chat_block_seen(&SetChatBlockSeenParams {
            id: lead.id.clone(),
            key: assistant("duplicate"),
            seen: true,
            lead_receipt: Some(duplicate_deliveries[0].clone()),
        })
        .is_err(),
        "a hint cannot disambiguate a reused assistant source ID"
    );
    let failed_hint = state(&reg, &lead.id, vec![assistant("duplicate")]);
    assert!(failed_hint.read.is_empty());
    assert!(failed_hint.unread.is_empty());
    assert!(
        failed_hint
            .lead
            .unwrap()
            .recent
            .iter()
            .all(|item| !item.seen)
    );
    assert!(
        reg.set_chat_block_seen(&SetChatBlockSeenParams {
            id: lead.id.clone(),
            key: assistant("duplicate"),
            seen: false,
            lead_receipt: None,
        })
        .unwrap()
    );
    let keys = duplicate_deliveries.iter().map(settlement).collect();
    let after = state(&reg, &lead.id, keys);
    assert!(
        after.read.is_empty(),
        "ambiguous assistant has no settlement alias"
    );
    assert!(
        after.unread.is_empty(),
        "ambiguous assistant has no settlement alias"
    );
    assert!(after.lead.unwrap().recent.iter().any(|item| !item.seen));
    assert!(
        reg.see_lead_replies(&SeeLeadRepliesParams {
            root_id: director.id.clone(),
            lead_id: lead.id.clone(),
            ids: duplicate_deliveries,
        })
        .unwrap(),
        "ambiguous alias must not suppress legacy receipts"
    );
    let after_automatic = state(&reg, &lead.id, vec![assistant("duplicate")]);
    assert_eq!(after_automatic.unread, [assistant("duplicate")]);
    assert!(
        after_automatic
            .lead
            .unwrap()
            .recent
            .iter()
            .filter(|item| item.reply.result.source_message_id.as_deref() == Some("duplicate"))
            .all(|item| item.seen)
    );
}
