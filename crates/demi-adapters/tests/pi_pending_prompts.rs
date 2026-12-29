//! Literal journal sequences exercise the adapter without Pi or a provider.

use demi_adapters::{
    driver::{Driver, Output, ReviewWitness},
    pi::PiCodec,
};
use demi_protocol::{
    acp::{NoticeSeverity, SessionUpdate},
    event::AgentEvent,
    ids::{AgentId, Timestamp},
    meta::{DemiMeta, Origin},
};
use serde_json::{Value, json};

fn codec() -> PiCodec {
    PiCodec::new(AgentId::from("queue-test"), 1, "s", "/repo")
}

fn input(c: &mut PiCodec, line: Value) {
    c.decode_input(&serde_json::to_vec(&line).unwrap(), Timestamp(1));
}

fn output(c: &mut PiCodec, line: Value) -> Vec<Output> {
    Driver::decode(c, &serde_json::to_vec(&line).unwrap(), Timestamp(1))
}

fn send(c: &mut PiCodec, id: &str, lane: &str, text: &str, origin: Option<Origin>) {
    input(
        c,
        json!({"type":"prompt","id":id,"message":text,"streamingBehavior":lane,"_meta":{"demi":{"origin":origin}}}),
    );
}

fn receipt(c: &mut PiCodec, id: &str, disposition: &str) -> Vec<Output> {
    output(
        c,
        json!({"type":"response","command":"prompt","id":id,"success":disposition != "refused","data":{"disposition":disposition}}),
    )
}

fn snapshot(c: &mut PiCodec, steering: &[&str], follow: &[&str]) -> Vec<Output> {
    output(
        c,
        json!({"type":"queue_update","steering":steering,"followUp":follow}),
    )
}

fn user(c: &mut PiCodec, text: &str) -> Vec<Output> {
    for edge in ["message_start", "message_end"] {
        let out = output(
            c,
            json!({"type":edge,"message":{"role":"user","content":text}}),
        );
        if edge == "message_end" {
            return out;
        }
        assert!(
            out.iter().all(|item| matches!(
                item,
                Output::Event(AgentEvent::Queue(_)) | Output::Review(ReviewWitness::Input(None))
            )),
            "a start may correct a preview but cannot prove a complete user message: {out:?}"
        );
    }
    unreachable!()
}

fn clearing(c: &mut PiCodec, id: &str) {
    input(c, json!({"type":"clear_queue","id":id}));
}

fn clear(
    c: &mut PiCodec,
    id: &str,
    success: bool,
    steering: &[&str],
    follow: &[&str],
) -> Vec<Output> {
    output(
        c,
        json!({"type":"response","command":"clear_queue","id":id,"success":success,"data":{"steering":steering,"followUp":follow}}),
    )
}

fn accepted(out: &[Output]) -> Vec<(&str, bool)> {
    out.iter()
        .filter_map(|o| match o {
            Output::Accepted { id, result } => Some((id.as_str(), result.is_ok())),
            _ => None,
        })
        .collect()
}

fn cleared_owner(out: &[Output]) -> Vec<&str> {
    out.iter()
        .filter_map(|o| match o {
            Output::QueueCleared { owner, .. } => Some(owner.iter().map(String::as_str)),
            _ => None,
        })
        .flatten()
        .collect()
}

fn user_origin(out: &[Output]) -> Option<Origin> {
    out.iter()
        .find_map(|o| match o {
            Output::Event(AgentEvent::Update(SessionUpdate::UserMessageChunk(c))) => {
                Some(DemiMeta::read(c.meta.as_ref()).origin)
            }
            _ => None,
        })
        .expect("the user message stays visible")
}

#[test]
fn attachment_prompt_is_not_restorable_from_an_unexpected_native_queue() {
    let projected = "Attached files (local paths):\n- \"/private-cache/file-0.txt\"";
    for projected_before_clear in [false, true] {
        let mut c = codec();
        input(
            &mut c,
            json!({"type":"prompt","id":"d1","message":projected,
            "_meta":{"demi":{"origin":"human","attachmentPromptExcerpt":"Attached files"}}}),
        );
        receipt(&mut c, "d1", "queued");
        if projected_before_clear {
            snapshot(&mut c, &[], &[projected]);
        }
        clearing(&mut c, "d2");
        let cleared = clear(&mut c, "d2", true, &[], &[projected]);
        assert!(cleared_owner(&cleared).is_empty());
        assert!(cleared.iter().any(
            |o| matches!(o, Output::QueueClearFailed { request_id, .. } if request_id == "d2")
        ));
    }
}

#[test]
fn queue_lanes_identify_same_text_only_after_correlated_prompt_receipts() {
    for (follow, steer) in [
        (Origin::Demi, Origin::Human),
        (Origin::Human, Origin::Director),
    ] {
        let mut c = codec();
        output(&mut c, json!({"type":"agent_start"}));
        user(&mut c, "initial");
        send(&mut c, "d1", "followUp", "same", Some(follow));
        send(&mut c, "d2", "steer", "same", Some(steer));
        let out = snapshot(&mut c, &["same"], &["same"]);
        assert!(accepted(&out).is_empty());
        assert!(
            matches!(&out[..], [Output::Event(AgentEvent::Queue(q))]
            if q.len() == 2 && q.iter().all(|row| row.origin.is_none())),
            "{out:?}"
        );
        assert!(accepted(&receipt(&mut c, "d1", "queued")).is_empty());
        let confirmed = receipt(&mut c, "d2", "queued");
        assert!(accepted(&confirmed).is_empty());
        assert!(
            confirmed
                .iter()
                .any(|out| matches!(out, Output::Event(AgentEvent::Queue(q))
            if q.len() == 2 && !q[0].follow_up && q[0].origin == Some(steer)
            && q[1].follow_up && q[1].origin == Some(follow)))
        );
        assert!(accepted(&snapshot(&mut c, &[], &["same"])).is_empty());
        let out = user(&mut c, "same");
        assert_eq!(accepted(&out), [("d2", true)]);
        assert_eq!(user_origin(&out), Some(steer));
        clearing(&mut c, "d3");
        assert!(accepted(&snapshot(&mut c, &[], &[])).is_empty());
        let out = clear(&mut c, "d3", true, &[], &["same"]);
        assert_eq!(accepted(&out), [("d1", false)]);
        assert_eq!(
            cleared_owner(&out),
            if follow == Origin::Human {
                vec!["same"]
            } else {
                vec![]
            }
        );
        let out = user(&mut c, "same");
        assert!(accepted(&out).is_empty());
        assert_eq!(user_origin(&out), None);
    }
}

#[test]
fn a_late_steer_does_not_identify_an_already_polled_follow_up() {
    // Both orders can yield the same public queue projection: Pi always
    // removes an equal steering row first, even if the core had drained the
    // follow-up before that steer arrived. Only the earlier poll is safe.
    for late in [false, true] {
        let mut c = codec();
        output(&mut c, json!({"type":"agent_start"}));
        user(&mut c, "initial");
        send(&mut c, "d1", "followUp", "same", Some(Origin::Human));
        snapshot(&mut c, &[], &["same"]);
        receipt(&mut c, "d1", "queued");
        if late {
            output(&mut c, json!({"type":"turn_end"}));
        }
        send(&mut c, "d2", "steer", "same", Some(Origin::Director));
        snapshot(&mut c, &["same"], &["same"]);
        receipt(&mut c, "d2", "queued");
        if !late {
            output(&mut c, json!({"type":"turn_end"}));
        }
        output(&mut c, json!({"type":"turn_start"}));
        snapshot(&mut c, &[], &["same"]);
        let out = user(&mut c, "same");
        if late {
            assert!(accepted(&out).is_empty(), "{out:?}");
            assert_eq!(user_origin(&out), None);
        } else {
            assert_eq!(accepted(&out), [("d2", true)]);
            assert_eq!(user_origin(&out), Some(Origin::Director));
        }
        clearing(&mut c, "d3");
        snapshot(&mut c, &[], &[]);
        let out = clear(&mut c, "d3", true, &[], &["same"]);
        if late {
            assert!(accepted(&out).is_empty(), "{out:?}");
            assert!(cleared_owner(&out).is_empty(), "{out:?}");
            assert!(
                matches!(out.last(), Some(Output::QueueClearFailed { request_id, .. }) if request_id == "d3")
            );
        } else {
            assert_eq!(accepted(&out), [("d1", false)]);
            assert_eq!(cleared_owner(&out), ["same"]);
        }
    }
}

const RESULT_BODY: &str = "<agent-result id=\"worker-1\" name=\"helper\" turn=\"1\" status=\"done\">\nDone\n</agent-result>";

#[test]
fn missing_poll_evidence_never_acks_a_matching_result_or_returns_it_as_owner_input() {
    for body in ["same", RESULT_BODY] {
        let mut c = codec();
        send(&mut c, "d1", "followUp", body, Some(Origin::Demi));
        receipt(&mut c, "d1", "queued");
        send(&mut c, "d2", "steer", body, Some(Origin::Human));
        receipt(&mut c, "d2", "queued");
        let both = snapshot(&mut c, &[body], &[body]);
        assert!(matches!(&both[..], [Output::Event(AgentEvent::Queue(q))]
            if q[0].origin == Some(Origin::Human) && !q[0].follow_up
            && q[1].origin == Some(Origin::Demi) && q[1].follow_up));
        snapshot(&mut c, &[], &[body]);
        let out = output(
            &mut c,
            json!({"type":"message_end","message":{"role":"user","content":body}}),
        );
        assert!(accepted(&out).is_empty(), "{out:?}");
        assert_eq!(user_origin(&out), None);
        clearing(&mut c, "d3");
        let cleared = clear(&mut c, "d3", true, &[], &[body]);
        assert!(accepted(&cleared).is_empty(), "{cleared:?}");
        assert!(cleared_owner(&cleared).is_empty());
        assert!(
            matches!(cleared.last(), Some(Output::QueueClearFailed { request_id, .. }) if request_id == "d3")
        );
    }
}

#[test]
fn a_native_run_opener_cannot_credit_a_queue_that_survived_an_abort() {
    for colliding_steer in [false, true] {
        let mut c = codec();
        output(&mut c, json!({"type":"agent_start"}));
        user(&mut c, "first run");
        send(&mut c, "d1", "followUp", RESULT_BODY, Some(Origin::Demi));
        snapshot(&mut c, &[], &[RESULT_BODY]);
        receipt(&mut c, "d1", "queued");
        if colliding_steer {
            send(&mut c, "d2", "steer", RESULT_BODY, Some(Origin::Human));
            snapshot(&mut c, &[RESULT_BODY], &[RESULT_BODY]);
            receipt(&mut c, "d2", "queued");
        }
        output(&mut c, json!({"type":"agent_settled","aborted":true}));
        output(&mut c, json!({"type":"agent_start"}));
        output(&mut c, json!({"type":"turn_start"}));
        // The public queue can lose a row to the opening message even
        // though this new run has not yet polled the old queue.
        let remaining = if colliding_steer {
            &[RESULT_BODY][..]
        } else {
            &[]
        };
        snapshot(&mut c, &[], remaining);
        let out = user(&mut c, RESULT_BODY);
        assert!(accepted(&out).is_empty(), "{out:?}");
        assert_eq!(user_origin(&out), None);
        if colliding_steer {
            // A later consumed steer can displace the follow-up's projection.
            snapshot(&mut c, &[], &[]);
            let out = user(&mut c, RESULT_BODY);
            assert!(accepted(&out).is_empty(), "{out:?}");
            assert_eq!(user_origin(&out), None);
        }
    }
}

#[test]
fn an_unidentified_run_opener_cannot_ack_a_queued_result() {
    let mut c = codec();
    let body = RESULT_BODY;
    send(&mut c, "d1", "followUp", body, Some(Origin::Demi));
    snapshot(&mut c, &[], &[body]);
    receipt(&mut c, "d1", "queued");
    // A native run was preparing the same text before the RPC got in.
    // The initial user event is published before the first possible poll.
    output(&mut c, json!({"type":"agent_start"}));
    output(&mut c, json!({"type":"turn_start"}));
    snapshot(&mut c, &[], &[]);
    let out = user(&mut c, body);
    assert!(accepted(&out).is_empty(), "{out:?}");
    assert_eq!(user_origin(&out), None);
}

#[test]
fn a_started_same_text_prompt_can_compete_with_the_removed_row() {
    let mut c = codec();
    send(&mut c, "d1", "steer", "same", Some(Origin::Agent));
    snapshot(&mut c, &["same"], &[]);
    receipt(&mut c, "d1", "queued");
    send(&mut c, "d2", "steer", "same", Some(Origin::Human));
    receipt(&mut c, "d2", "started");
    // Pi removes by text before emitting user start; the started prompt
    // could have caused that lookup without consuming the queued delivery.
    snapshot(&mut c, &[], &[]);
    let out = user(&mut c, "same");
    assert!(accepted(&out).is_empty(), "{out:?}");
    assert_eq!(user_origin(&out), None);
}

#[test]
fn unseen_queue_rows_do_not_supply_receipts_even_for_a_single_prompt() {
    let mut c = codec();
    send(&mut c, "d1", "followUp", "same", Some(Origin::Demi));
    receipt(&mut c, "d1", "queued");
    let out = user(&mut c, "same");
    assert!(accepted(&out).is_empty(), "{out:?}");
    assert_eq!(user_origin(&out), None);
}

#[test]
fn one_append_and_its_own_receipt_can_resolve_overlapping_preflight() {
    let mut c = codec();
    send(&mut c, "d1", "steer", "first", Some(Origin::Human));
    send(&mut c, "d2", "steer", "second", Some(Origin::Director));
    let preview = snapshot(&mut c, &["first"], &[]);
    assert!(
        matches!(&preview[..], [Output::Event(AgentEvent::Queue(q))]
        if q[0].origin.is_none()),
        "{preview:?}"
    );
    let confirmed = receipt(&mut c, "d1", "queued");
    assert!(
        confirmed
            .iter()
            .any(|o| matches!(o, Output::Event(AgentEvent::Queue(q))
        if q[0].origin == Some(Origin::Human))),
        "{confirmed:?}"
    );
    assert!(accepted(&confirmed).is_empty());
    snapshot(&mut c, &[], &[]);
    let out = user(&mut c, "first");
    assert_eq!(accepted(&out), [("d1", true)]);
    assert_eq!(user_origin(&out), Some(Origin::Human));
    snapshot(&mut c, &["second"], &[]);
    receipt(&mut c, "d2", "queued");
    snapshot(&mut c, &[], &[]);
    let out = user(&mut c, "second");
    assert_eq!(accepted(&out), [("d2", true)]);
    assert_eq!(user_origin(&out), Some(Origin::Director));
}

#[test]
fn transformed_prompt_overlapping_literal_input_is_not_an_owner_steer() {
    for consume_first in [true, false] {
        let mut c = codec();
        send(
            &mut c,
            "d1",
            "steer",
            "rewritten by extension",
            Some(Origin::Agent),
        );
        send(&mut c, "d2", "steer", "literal", Some(Origin::Human));
        let preview = snapshot(&mut c, &["literal"], &[]);
        assert!(
            matches!(&preview[..], [Output::Event(AgentEvent::Queue(q))]
            if q.len() == 1 && q[0].origin.is_none()),
            "{preview:?}"
        );
        receipt(&mut c, "d1", "queued");
        snapshot(&mut c, &["literal", "literal"], &[]);
        receipt(&mut c, "d2", "queued");
        if consume_first {
            snapshot(&mut c, &["literal"], &[]);
            let out = user(&mut c, "literal");
            assert!(accepted(&out).is_empty(), "{out:?}");
            assert_eq!(user_origin(&out), None);
        }
        clearing(&mut c, "d3");
        snapshot(&mut c, &[], &[]);
        let rows = vec!["literal"; if consume_first { 1 } else { 2 }];
        let out = clear(&mut c, "d3", true, &rows, &[]);
        assert!(cleared_owner(&out).is_empty(), "{out:?}");
        assert!(accepted(&out).is_empty(), "{out:?}");
    }
}

#[test]
fn same_text_without_lane_removal_does_not_choose_a_delivery_id() {
    for lane in ["steer", "followUp"] {
        let mut c = codec();
        send(&mut c, "d1", "followUp", "same", Some(Origin::Demi));
        receipt(&mut c, "d1", "queued");
        send(&mut c, "d2", lane, "same", Some(Origin::Human));
        receipt(&mut c, "d2", "queued");
        let out = user(&mut c, "same");
        assert!(accepted(&out).is_empty(), "{out:?}");
        assert_eq!(user_origin(&out), None);
        let out = user(&mut c, "same");
        assert!(accepted(&out).is_empty(), "{out:?}");
    }
}

#[test]
fn an_unwitnessed_removal_cannot_lend_owner_identity_to_a_later_equal_peer_row() {
    let mut c = codec();
    send(&mut c, "d1", "steer", "same", Some(Origin::Human));
    snapshot(&mut c, &["same"], &[]);
    receipt(&mut c, "d1", "queued");
    // The first owner row was consumed but its removal update was lost.
    let out = user(&mut c, "same");
    assert!(accepted(&out).is_empty());
    send(&mut c, "d2", "steer", "same", Some(Origin::Agent));
    // The new row looks like an unchanged prefix in Pi's projection.
    let preview = snapshot(&mut c, &["same"], &[]);
    receipt(&mut c, "d2", "queued");
    clearing(&mut c, "d3");
    snapshot(&mut c, &[], &[]);
    let out = clear(&mut c, "d3", true, &["same"], &[]);
    assert!(cleared_owner(&out).is_empty(), "{out:?}");
    assert!(accepted(&out).is_empty(), "{out:?}");
    assert!(matches!(out.last(), Some(Output::QueueClearFailed { .. })));
    assert!(matches!(&preview[..], [Output::Event(AgentEvent::Queue(q))]
        if q.len() == 1 && q[0].origin.is_none()));
}

#[test]
fn a_displaced_row_does_not_hide_a_distinct_later_steer() {
    let mut c = codec();
    output(&mut c, json!({"type":"agent_start"}));
    user(&mut c, "first");
    send(&mut c, "d1", "steer", "old", Some(Origin::Demi));
    snapshot(&mut c, &["old"], &[]);
    receipt(&mut c, "d1", "queued");
    output(&mut c, json!({"type":"agent_settled","aborted":true}));
    output(&mut c, json!({"type":"agent_start"}));
    snapshot(&mut c, &[], &[]);
    assert!(accepted(&user(&mut c, "old")).is_empty());
    send(&mut c, "d2", "steer", "new", Some(Origin::Human));
    snapshot(&mut c, &["new"], &[]);
    let preview = receipt(&mut c, "d2", "queued");
    assert!(
        preview
            .iter()
            .any(|o| matches!(o, Output::Event(AgentEvent::Queue(q))
        if q.len() == 1 && q[0].origin == Some(Origin::Human))),
        "{preview:?}"
    );
    snapshot(&mut c, &[], &[]);
    assert_eq!(accepted(&user(&mut c, "new")), [("d2", true)]);
}

#[test]
fn separate_same_lane_appends_preserve_fifo_rows_but_bulk_duplicates_do_not() {
    for individual in [true, false] {
        let mut c = codec();
        send(&mut c, "d1", "steer", "same", Some(Origin::Agent));
        if individual {
            snapshot(&mut c, &["same"], &[]);
        }
        receipt(&mut c, "d1", "queued");
        send(&mut c, "d2", "steer", "same", Some(Origin::Human));
        snapshot(&mut c, &["same", "same"], &[]);
        receipt(&mut c, "d2", "queued");
        snapshot(&mut c, &["same"], &[]);
        let out = user(&mut c, "same");
        if individual {
            assert_eq!(accepted(&out), [("d1", true)]);
            assert_eq!(user_origin(&out), Some(Origin::Agent));
        } else {
            assert!(accepted(&out).is_empty(), "{out:?}");
            assert_eq!(user_origin(&out), None);
        }
        clearing(&mut c, "d3");
        snapshot(&mut c, &[], &[]);
        let out = clear(&mut c, "d3", true, &["same"], &[]);
        if individual {
            assert_eq!(accepted(&out), [("d2", false)]);
            assert_eq!(cleared_owner(&out), ["same"]);
        } else {
            assert!(accepted(&out).is_empty(), "{out:?}");
            assert!(cleared_owner(&out).is_empty(), "{out:?}");
            assert!(
                matches!(out.last(), Some(Output::QueueClearFailed { request_id, .. }) if request_id == "d3"),
                "{out:?}"
            );
        }
    }
}

#[test]
fn observed_user_before_queue_receipt_waits_for_correlated_success() {
    for resolution in ["queued", "refused", "handled"] {
        let mut c = codec();
        send(&mut c, "d1", "steer", "same", Some(Origin::Agent));
        snapshot(&mut c, &["same"], &[]);
        snapshot(&mut c, &[], &[]);
        let out = user(&mut c, "same");
        assert!(accepted(&out).is_empty(), "{out:?}");
        assert_eq!(user_origin(&out), None);
        let out = receipt(&mut c, "d1", resolution);
        // The regular RPC owns handled/refused receipts; only queued needs
        // the matcher to remember and combine the earlier user evidence.
        assert_eq!(accepted(&out), [("d1", resolution != "refused")]);
        let out = user(&mut c, "same");
        assert!(accepted(&out).is_empty(), "{out:?}");
        assert_eq!(user_origin(&out), None);
    }
}

#[test]
fn a_native_row_during_input_preflight_is_not_authority_to_restore_an_owner_draft() {
    let mut c = codec();
    send(&mut c, "d1", "steer", "owner text", Some(Origin::Human));
    snapshot(&mut c, &["owner text"], &[]);
    clearing(&mut c, "d2");
    snapshot(&mut c, &[], &[]);
    let out = clear(&mut c, "d2", true, &["owner text"], &[]);
    assert!(cleared_owner(&out).is_empty());
    assert!(accepted(&out).is_empty());
    assert!(
        matches!(out.last(), Some(Output::QueueClearFailed { request_id, .. }) if request_id == "d2")
    );
    receipt(&mut c, "d1", "handled");
    let out = user(&mut c, "owner text");
    assert_eq!(user_origin(&out), None);
    assert!(accepted(&out).is_empty());
}

#[test]
fn clear_reply_does_not_claim_a_same_text_row_appended_after_the_empty_snapshot() {
    let mut c = codec();
    send(&mut c, "d1", "steer", "same", Some(Origin::Agent));
    snapshot(&mut c, &["same"], &[]);
    receipt(&mut c, "d1", "queued");
    clearing(&mut c, "d2");
    snapshot(&mut c, &[], &[]);
    send(&mut c, "d3", "steer", "same", Some(Origin::Human));
    snapshot(&mut c, &["same"], &[]);
    receipt(&mut c, "d3", "queued");
    let out = clear(&mut c, "d2", true, &["same"], &[]);
    assert_eq!(accepted(&out), [("d1", false)]);
    assert!(cleared_owner(&out).is_empty());
    snapshot(&mut c, &[], &[]);
    let out = user(&mut c, "same");
    assert_eq!(accepted(&out), [("d3", true)]);
    assert_eq!(user_origin(&out), Some(Origin::Human));
}

#[test]
fn clear_is_correlated_and_does_not_return_transformed_or_ambiguous_text_as_owner() {
    let mut c = codec();
    send(&mut c, "d1", "steer", "original", Some(Origin::Agent));
    snapshot(&mut c, &["extension rewrite"], &["native"]);
    receipt(&mut c, "d1", "queued");
    send(
        &mut c,
        "d2",
        "followUp",
        "unrelated",
        Some(Origin::Director),
    );
    let out = clear(
        &mut c,
        "unsolicited",
        true,
        &["extension rewrite"],
        &["native"],
    );
    assert!(out.is_empty(), "{out:?}");
    clearing(&mut c, "d3");
    snapshot(&mut c, &[], &[]);
    let out = clear(&mut c, "d3", true, &["extension rewrite"], &["native"]);
    assert!(accepted(&out).is_empty(), "{out:?}");
    assert_eq!(cleared_owner(&out), ["native"]);
    let Some(Output::QueueCleared {
        request_id,
        warning: Some(warning),
        ..
    }) = out.last()
    else {
        panic!("a mixed clear must carry a warning: {out:?}");
    };
    assert_eq!(request_id, "d3");
    assert!(
        out.iter().any(|entry| matches!(entry,
            Output::Event(AgentEvent::Update(SessionUpdate::Notice(n)))
                if n.severity == NoticeSeverity::Warning && &n.title == warning
        )),
        "the same warning must remain in the transcript: {out:?}"
    );
    receipt(&mut c, "d2", "queued");
    snapshot(&mut c, &[], &["unrelated"]);
    snapshot(&mut c, &[], &[]);
    let out = user(&mut c, "unrelated");
    assert_eq!(accepted(&out), [("d2", true)]);
    assert_eq!(user_origin(&out), Some(Origin::Director));
}

#[test]
fn a_partial_clear_without_a_snapshot_does_not_reassign_a_rewritten_prompt() {
    let mut c = codec();
    send(&mut c, "d1", "steer", "before rewrite", Some(Origin::Agent));
    receipt(&mut c, "d1", "queued");
    send(&mut c, "d2", "steer", "literal", Some(Origin::Human));
    receipt(&mut c, "d2", "queued");
    clearing(&mut c, "d3");
    let out = clear(&mut c, "d3", true, &["literal"], &[]);
    assert!(accepted(&out).is_empty(), "{out:?}");
    assert!(cleared_owner(&out).is_empty(), "{out:?}");
    assert!(
        matches!(out.last(), Some(Output::QueueClearFailed { request_id, .. }) if request_id == "d3")
    );
}

#[test]
fn clear_without_a_snapshot_cannot_distinguish_a_native_literal_from_a_peer_rewrite() {
    for mode in [Some("followUp"), None] {
        let mut c = codec();
        if let Some(mode) = mode {
            send(&mut c, "peer", mode, "same", Some(Origin::Agent));
        } else {
            input(
                &mut c,
                json!({"type":"prompt","id":"peer","message":"same","_meta":{"demi":{"origin":"agent"}}}),
            );
        }
        receipt(&mut c, "peer", "queued");
        clearing(&mut c, "clear");
        // The peer's text might have become "rewrite" while "same" was native.
        let out = clear(&mut c, "clear", true, &[], &["same", "rewrite"]);
        assert!(accepted(&out).is_empty(), "{mode:?}: {out:?}");
        assert!(cleared_owner(&out).is_empty(), "{mode:?}: {out:?}");
        assert!(
            matches!(out.last(), Some(Output::QueueClearFailed { request_id, .. }) if request_id == "clear")
        );
    }
}

#[test]
fn overlapping_clears_cannot_claim_an_empty_snapshot_with_no_unique_owner() {
    let mut c = codec();
    snapshot(&mut c, &[], &["native"]);
    clearing(&mut c, "a");
    clearing(&mut c, "b");
    snapshot(&mut c, &[], &[]);
    for id in ["b", "a"] {
        let out = clear(&mut c, id, true, &[], &["native"]);
        assert!(cleared_owner(&out).is_empty(), "{id}: {out:?}");
        assert!(
            matches!(out.last(), Some(Output::QueueClearFailed { request_id, .. }) if request_id == id)
        );
    }
}

#[test]
fn a_later_clear_result_does_not_steal_or_discard_the_earlier_clears_snapshot() {
    for (success, later_text) in [
        (false, &["peer"][..]),
        (true, &[][..]),
        (true, &["peer"][..]),
    ] {
        let mut c = codec();
        send(&mut c, "peer", "followUp", "peer", Some(Origin::Agent));
        snapshot(&mut c, &[], &["peer"]);
        receipt(&mut c, "peer", "queued");
        clearing(&mut c, "a");
        snapshot(&mut c, &[], &[]);
        clearing(&mut c, "b");
        let out = clear(&mut c, "b", success, &[], later_text);
        assert!(accepted(&out).is_empty(), "{out:?}");
        assert!(cleared_owner(&out).is_empty(), "{out:?}");
        if success && later_text.is_empty() {
            assert!(
                matches!(out.last(), Some(Output::QueueCleared { request_id, warning: None, .. }) if request_id == "b")
            );
        } else {
            assert!(
                matches!(out.last(), Some(Output::QueueClearFailed { request_id, .. }) if request_id == "b")
            );
        }
        let duplicate = clear(&mut c, "b", success, &[], later_text);
        assert!(
            duplicate.iter().all(|o| matches!(o, Output::Event(_))),
            "{duplicate:?}"
        );
        let out = clear(&mut c, "a", true, &[], &["peer"]);
        assert_eq!(accepted(&out), [("peer", false)], "{out:?}");
        assert!(
            matches!(out.last(), Some(Output::QueueCleared { request_id, owner, others, warning: None })
            if request_id == "a" && owner.is_empty() && others[0].origin == Some(Origin::Agent))
        );
        assert!(clear(&mut c, "a", true, &[], &["peer"]).is_empty());
    }
}

#[test]
fn failed_clear_does_not_cancel_or_return_live_rows() {
    let mut c = codec();
    send(&mut c, "d1", "steer", "same", Some(Origin::Agent));
    snapshot(&mut c, &["same"], &[]);
    receipt(&mut c, "d1", "queued");
    clearing(&mut c, "d2");
    let out = clear(&mut c, "d2", false, &["same"], &[]);
    assert!(
        out.iter().any(
            |o| matches!(o, Output::QueueClearFailed { request_id, .. } if request_id == "d2")
        ),
        "{out:?}"
    );
    assert!(
        !out.iter().any(|o| matches!(o, Output::QueueCleared { .. })),
        "{out:?}"
    );
    assert!(accepted(&out).is_empty());
    snapshot(&mut c, &[], &[]);
    assert_eq!(accepted(&user(&mut c, "same")), [("d1", true)]);
}

#[test]
fn missing_records_fence_queue_provenance_without_hiding_the_user() {
    let mut c = codec();
    send(&mut c, "d1", "steer", "same", Some(Origin::Agent));
    snapshot(&mut c, &["same"], &[]);
    receipt(&mut c, "d1", "queued");
    Driver::history_gap(&mut c);
    snapshot(&mut c, &[], &[]);
    let out = user(&mut c, "same");
    assert_eq!(user_origin(&out), None);
    assert!(accepted(&out).is_empty());

    input(&mut c, json!({"type":"get_state","id":"d2"}));
    output(
        &mut c,
        json!({"type":"response","command":"get_state","id":"d2","success":true,
        "data":{"isStreaming":false,"pendingMessageCount":0}}),
    );
    send(&mut c, "d3", "steer", "same", Some(Origin::Human));
    snapshot(&mut c, &["same"], &[]);
    receipt(&mut c, "d3", "queued");
    snapshot(&mut c, &[], &[]);
    let out = user(&mut c, "same");
    assert_eq!(accepted(&out), [("d3", true)]);
    assert_eq!(user_origin(&out), Some(Origin::Human));
}

#[test]
fn explicit_legacy_and_native_rows_keep_their_owner_fallback() {
    let mut c = codec();
    send(&mut c, "d1", "steer", "legacy", None);
    snapshot(&mut c, &["legacy"], &["native"]);
    receipt(&mut c, "d1", "queued");
    clearing(&mut c, "d2");
    snapshot(&mut c, &[], &[]);
    let out = clear(&mut c, "d2", true, &["legacy"], &["native"]);
    assert_eq!(accepted(&out), [("d1", false)]);
    assert_eq!(cleared_owner(&out), ["legacy", "native"]);
}

#[test]
fn clear_never_restores_legacy_topic_text_into_ordinary_chats() {
    // Markers are negative evidence even if malformed (including null).
    for key in ["topicOrigin", "topicOriginV2"] {
        for (lane, origin) in [(None, Origin::Human), (Some("steer"), Origin::Agent)] {
            let mut c = codec();
            send(
                &mut c,
                "ordinary",
                "followUp",
                "ordinary draft",
                Some(Origin::Human),
            );
            snapshot(&mut c, &[], &["ordinary draft"]);
            receipt(&mut c, "ordinary", "queued");

            let mut scoped = json!({"type":"prompt","id":"old","message":"scoped draft","_meta":{"demi":{"origin":origin}}});
            scoped["_meta"]["demi"][key] = Value::Null;
            if let Some(lane) = lane {
                scoped["streamingBehavior"] = json!(lane);
            }
            input(&mut c, scoped);
            // A transformed idle-only row cannot be attributed. A (malformed)
            // legacy prompt with a lane can match a row, but is never restored.
            let text = if lane.is_none() {
                "rewritten draft"
            } else {
                "scoped draft"
            };
            snapshot(&mut c, &[text], &["ordinary draft"]);
            receipt(&mut c, "old", "queued");
            clearing(&mut c, "clear");
            snapshot(&mut c, &[], &[]);
            let out = clear(&mut c, "clear", true, &[text], &["ordinary draft"]);
            assert!(
                matches!(out.last(), Some(Output::QueueCleared { owner, others, warning, .. })
                if owner == &["ordinary draft"] && others.is_empty() && warning.is_some() == lane.is_none()),
                "{key}: {out:?}"
            );
        }
    }
}
