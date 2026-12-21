use super::*;
use crate::daemon::test_support::{director_record, record, temp_registry};
use crate::registry::AgentRecord;
use demi_adapters::driver::{ReportWitness, Settlement};
use demi_protocol::agent::{Lifecycle, ReportOutcome};
use demi_protocol::chat::{
    ChatBlockKind, ChatStateParams, SetChatBlockSeenParams, SetChatPresentationParams,
};
use demi_protocol::delivery::RESULT_TEXT_CAP;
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

fn result(seq: u64, source: Option<&str>) -> Settlement {
    Settlement {
        source_message_id: source.map(str::to_owned),
        text: format!("reply {seq}"),
        status: TurnStatus::Done,
        error: None,
        usage: None,
        report: None,
    }
}

fn settle(reg: &Registry, worker: &AgentRecord, seq: u64, source: Option<&str>) {
    reg.settle(worker, 1, seq, Timestamp(seq), result(seq, source), None)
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

fn folded(state: &ChatState, seen: bool) -> Vec<ChatBlockKey> {
    state
        .blocks
        .iter()
        .filter(|block| block.seen == Some(seen))
        .map(|block| block.key.clone())
        .collect()
}

#[test]
fn state_distinguishes_never_touched_from_explicit_unread_and_persists_alias_receipt() {
    let (dir, reg) = temp_registry();
    let director = root(&reg, "director");
    let lead = child(&reg, &director, "lead");
    assert_eq!(state(&reg, &lead.id, vec![]).lead.unwrap().through_turn, 0);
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
        vec![
            assistant.clone(),
            settlement.clone(),
            untouched.clone(),
            assistant.clone(),
            settlement.clone(),
        ],
    );
    assert!(!initial.all_activity);
    let lead_state = initial.lead.unwrap();
    assert_eq!(lead_state.root_id, director.id);
    assert_eq!(lead_state.through_turn, 1);
    assert_eq!(lead_state.recent.len(), 1);
    assert_eq!(
        initial.blocks,
        [
            ChatBlockState {
                key: assistant.clone(),
                seen: None,
                link: Some(ChatLeadLink {
                    id: delivery.clone(),
                    turn: 1,
                    passive_text: Some("reply 1".into()),
                    report_outcome: None,
                }),
            },
            ChatBlockState {
                key: settlement.clone(),
                seen: None,
                link: Some(ChatLeadLink {
                    id: delivery.clone(),
                    turn: 1,
                    passive_text: None,
                    report_outcome: None,
                }),
            },
            ChatBlockState {
                key: untouched,
                seen: None,
                link: None,
            },
        ]
    );

    assert!(
        reg.set_chat_block_seen(&SetChatBlockSeenParams {
            id: lead.id.clone(),
            key: assistant.clone(),
            seen: true,
            lead_receipt: Some(delivery.clone()),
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
    assert_eq!(folded(&read, true), [assistant.clone(), settlement.clone()]);
    assert_eq!(read.blocks[0].link.as_ref().unwrap().passive_text, None);
    assert!(read.lead.unwrap().recent[0].seen);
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
            lead_receipt: Some(delivery.clone()),
        })
        .unwrap()
    );
    let unread = state(&reg, &lead.id, vec![assistant.clone(), settlement.clone()]);
    assert_eq!(
        folded(&unread, false),
        [assistant.clone(), settlement.clone()]
    );
    assert_eq!(unread.blocks[0].link.as_ref().unwrap().passive_text, None);
    assert!(!unread.lead.unwrap().recent[0].seen);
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
    assert_eq!(folded(&reopened, false), [assistant, settlement]);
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
fn passive_receipts_are_idempotent_and_do_not_fold() {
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
    assert_eq!(state.blocks[0].seen, None, "passive receipt is not a fold");
    assert_eq!(state.blocks[0].link.as_ref().unwrap().passive_text, None);
    assert!(state.lead.unwrap().recent[0].seen);

    // A repeated passive receipt does not change state.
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
    assert_eq!(folded(&before, false), [alias.clone(), key.clone()]);
    assert!(
        before.blocks.iter().all(|block| block
            .link
            .as_ref()
            .is_some_and(|link| link.id == delivery && link.passive_text.is_none())),
        "an explicit unread predating settlement blocks passive text on the alias"
    );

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
    assert_eq!(folded(&after, true), [key, alias]);
    assert!(after.lead.unwrap().recent[0].seen);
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
            lead_receipt: Some(old_result.clone()),
        })
        .unwrap()
    );

    let next = director_record(AgentId("new".into()));
    reg.replace_director(&old.id, &next, None, None).unwrap();
    reg.remove_agent(&old.id).unwrap();
    let after = state(&reg, &lead.id, vec![source.clone(), old_key.clone()]);
    assert_eq!(folded(&after, true), [source.clone(), old_key.clone()]);
    assert!(after.blocks.iter().all(|block| block.link.is_none()));
    let lane = after.lead.unwrap();
    assert_eq!(lane.root_id, next.id);
    assert_eq!(lane.through_turn, 1);
    assert!(lane.recent.is_empty());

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
        vec![source.clone(), old_key.clone(), new_key.clone()],
    );
    assert_eq!(folded(&after, true), [old_key]);
    assert_eq!(after.lead.unwrap().through_turn, 2);
    assert!(after.blocks[..2].iter().all(|block| block.link.is_none()));
    assert_eq!(
        after.blocks[2],
        ChatBlockState {
            key: new_key,
            seen: None,
            link: Some(ChatLeadLink {
                id: new_result,
                turn: 2,
                passive_text: None,
                report_outcome: None,
            }),
        }
    );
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

    for (key, receipt) in [
        (assistant("assistant-message"), Some(foreign_delivery)),
        (assistant("other-message"), Some(own_delivery.clone())),
        (
            settlement(&DeliveryId("other-delivery".into())),
            Some(own_delivery.clone()),
        ),
    ] {
        assert_eq!(
            reg.set_chat_block_seen(&SetChatBlockSeenParams {
                id: lead.id.clone(),
                key,
                seen: true,
                lead_receipt: receipt,
            })
            .unwrap_err()
            .to_string(),
            "expected lead receipt does not match the current chat block",
        );
    }
    let after = state(
        &reg,
        &lead.id,
        vec![assistant("assistant-message"), settlement(&own_delivery)],
    );
    assert!(after.blocks.iter().all(|block| block.seen.is_none()));
    assert!(!after.lead.unwrap().recent[0].seen);
}

#[test]
fn exact_chat_links_carry_only_verified_outcome_and_preserve_passive_text() {
    let (_dir, reg) = temp_registry();
    let director = root(&reg, "director");
    let lead = child(&reg, &director, "lead");
    reg.set_lifecycle(&lead.id, &Lifecycle::Running).unwrap();
    reg.insert_launch(&lead.id, 1).unwrap();
    let authority = reg.authority(&lead.id).unwrap().unwrap();
    for (seq, outcome, text) in [
        (
            1,
            Some(ReportOutcome::Complete),
            "Outcome: complete\r\nDone",
        ),
        (2, Some(ReportOutcome::Chat), "Outcome: chat\nA reply"),
        (3, Some(ReportOutcome::Blocked), "Outcome: blocked\nWaiting"),
        (4, Some(ReportOutcome::Missing), "No verified header"),
        (
            5,
            None,
            "Outcome: complete\nLooks complete but was not witnessed",
        ),
    ] {
        let source = format!("outcome-{seq}");
        let id = DeliveryId(format!("{}/1/{seq}", lead.id));
        let settled = Settlement {
            text: text.into(),
            report: outcome.map(|outcome| ReportWitness {
                authority: authority.clone(),
                outcome,
            }),
            ..result(seq, Some(&source))
        };
        reg.settle(&lead, 1, seq, Timestamp(seq), settled, None)
            .unwrap();
        let projected = state(
            &reg,
            &lead.id,
            vec![assistant(&source), settlement(&id), assistant("not-found")],
        );
        assert_eq!(
            projected.blocks[0].link,
            Some(ChatLeadLink {
                id: id.clone(),
                turn: seq as u32,
                passive_text: Some(text.into()),
                report_outcome: outcome,
            })
        );
        assert_eq!(
            projected.blocks[1].link,
            Some(ChatLeadLink {
                id,
                turn: seq as u32,
                passive_text: None,
                report_outcome: outcome,
            })
        );
        assert!(projected.blocks[2].link.is_none());
        assert_eq!(projected.lead.unwrap().recent[0].reply.result.text, text);
    }
}

#[test]
fn explicit_local_intent_cannot_adopt_a_new_lead_receipt() {
    let (_dir, reg) = temp_registry();
    let director = root(&reg, "director");
    let lead = child(&reg, &director, "lead");
    let key = assistant("assistant-message");
    let painted = state(&reg, &lead.id, vec![key.clone()]);
    assert!(painted.blocks[0].link.is_none());
    settle(&reg, &lead, 1, Some(&key.id));
    let current = state(&reg, &lead.id, vec![key.clone()]);
    assert!(current.blocks[0].link.is_some());
    assert!(
        reg.set_chat_block_seen(&SetChatBlockSeenParams {
            id: lead.id.clone(),
            key: key.clone(),
            seen: true,
            lead_receipt: None,
        })
        .is_err()
    );
    assert_eq!(state(&reg, &lead.id, vec![key]), current);
    assert_eq!(reg.new_lead_replies(&director.id).unwrap(), [lead.id]);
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
    assert_eq!(
        page.blocks[0].link,
        Some(ChatLeadLink {
            id: DeliveryId(format!("{}/1/1", lead.id)),
            turn: 1,
            passive_text: Some("reply 1".into()),
            report_outcome: None,
        })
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
        duplicate.blocks[0].link.is_none(),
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
    assert_eq!(failed_hint.blocks[0].seen, None);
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
    let unique = assistant("source-1");
    let mut keys: Vec<_> = duplicate_deliveries.iter().map(settlement).collect();
    keys.extend([assistant("duplicate"), unique.clone()]);
    let after = state(&reg, &lead.id, keys);
    assert!(folded(&after, true).is_empty());
    assert_eq!(
        folded(&after, false),
        [assistant("duplicate")],
        "ambiguous assistant's explicit local fold never applies to settlement keys"
    );
    assert_eq!(after.blocks.len(), 4);
    for (block, delivery) in after.blocks[..2].iter().zip(&duplicate_deliveries) {
        let link = block.link.as_ref().unwrap();
        assert_eq!(block.key, settlement(delivery));
        assert_eq!(&link.id, delivery);
        assert!(link.passive_text.is_none());
    }
    assert!(after.blocks[2].link.is_none());
    assert_eq!(after.blocks[3].key, unique);
    assert_eq!(
        after.blocks[3]
            .link
            .as_ref()
            .unwrap()
            .passive_text
            .as_deref(),
        Some("reply 1")
    );
    assert!(
        !reg.see_lead_replies(&SeeLeadRepliesParams {
            root_id: director.id.clone(),
            lead_id: lead.id.clone(),
            ids: duplicate_deliveries,
        })
        .unwrap(),
        "ambiguous assistant must not grant a passive receipt"
    );
}

#[test]
fn failed_reuse_revokes_old_proof_even_outside_the_lane_and_recent_page() {
    let (_dir, reg) = temp_registry();
    let director = root(&reg, "director");
    let lead = child(&reg, &director, "lead");
    let source = assistant("old-source");
    settle(&reg, &lead, 1, Some(&source.id));
    let delivery = DeliveryId(format!("{}/1/1", lead.id));
    let exact = settlement(&delivery);
    let newest = MAX_CHAT_RECENT_LEAD_REPLIES as u64 + 1;
    for seq in 2..=newest {
        settle(&reg, &lead, seq, Some(&format!("source-{seq}")));
    }
    let snapshot = || state(&reg, &lead.id, vec![source.clone(), exact.clone()]);
    let before = snapshot();
    let lane = before.lead.as_ref().unwrap();
    assert_eq!(lane.through_turn, newest as u32);
    assert!(lane.recent.iter().all(|item| item.reply.id != delivery));
    assert_eq!(
        before.blocks[0]
            .link
            .as_ref()
            .unwrap()
            .passive_text
            .as_deref(),
        Some("reply 1")
    );

    let seq = newest + 1;
    let failed = Settlement {
        status: TurnStatus::Error,
        error: Some("failed".into()),
        ..result(seq, Some(&source.id))
    };
    reg.settle(&lead, 1, seq, Timestamp(seq), failed, None)
        .unwrap();
    let after = snapshot();
    let after_lane = after.lead.as_ref().unwrap();
    assert_eq!(after_lane.through_turn, seq as u32);
    assert_eq!(
        after_lane.recent, lane.recent,
        "failed turns are not audit replies"
    );
    assert!(after.blocks[0].link.is_none());
    assert_eq!(after.blocks[1], before.blocks[1]);
    assert!(
        !reg.see_lead_replies(&SeeLeadRepliesParams {
            root_id: director.id.clone(),
            lead_id: lead.id.clone(),
            ids: vec![delivery.clone()],
        })
        .unwrap(),
        "previously issued assistant proof cannot mark the old reply"
    );
    assert_eq!(snapshot(), after);
    assert_eq!(
        reg.new_lead_replies(&director.id).unwrap().as_slice(),
        std::slice::from_ref(&lead.id)
    );

    // The exact settlement remains explicitly readable even though its
    // assistant source is no longer uniquely certified.
    assert!(
        reg.set_chat_block_seen(&SetChatBlockSeenParams {
            id: lead.id.clone(),
            key: exact.clone(),
            seen: true,
            lead_receipt: Some(delivery),
        })
        .unwrap()
    );
    let state = state(&reg, &lead.id, vec![source, exact.clone()]);
    assert_eq!(folded(&state, true), [exact]);
}

#[test]
fn source_less_truncated_or_erroneous_replies_never_supply_passive_proof() {
    let (_dir, reg) = temp_registry();
    let director = root(&reg, "director");
    let lead = child(&reg, &director, "lead");
    let truncated = Settlement {
        text: "x".repeat(RESULT_TEXT_CAP + 1),
        ..result(2, Some("truncated"))
    };
    let erroneous = Settlement {
        error: Some("contradictory completed result".into()),
        ..result(3, Some("error"))
    };
    for (seq, payload) in [(1, result(1, None)), (2, truncated), (3, erroneous)] {
        reg.settle(&lead, 1, seq, Timestamp(seq), payload, None)
            .unwrap();
    }
    let ids: Vec<_> = (1..=3)
        .map(|seq| DeliveryId(format!("{}/1/{seq}", lead.id)))
        .collect();
    let keys: Vec<_> = ids
        .iter()
        .map(settlement)
        .chain([
            assistant("truncated"),
            assistant("error"),
            assistant("reply 1"),
        ])
        .collect();
    let before = state(&reg, &lead.id, keys.clone());
    assert_eq!(before.blocks.len(), 6);
    assert!(before.blocks[..5].iter().all(|block| {
        block
            .link
            .as_ref()
            .is_some_and(|link| link.passive_text.is_none())
    }));
    assert!(before.blocks[5].link.is_none());
    assert!(
        !reg.see_lead_replies(&SeeLeadRepliesParams {
            root_id: director.id.clone(),
            lead_id: lead.id.clone(),
            ids,
        })
        .unwrap()
    );
    assert_eq!(state(&reg, &lead.id, keys), before);
}
