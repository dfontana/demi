//! Literal journal sequences exercise the adapter without Pi or a provider.

use demi_adapters::{
    driver::{Driver, Output},
    pi::PiCodec,
};
use demi_protocol::{
    acp::SessionUpdate,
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
            out.is_empty(),
            "a start does not prove a complete user message: {out:?}"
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
fn queue_lanes_identify_same_text_even_before_prompt_receipts() {
    for (follow, steer) in [
        (Origin::Demi, Origin::Human),
        (Origin::Human, Origin::Director),
    ] {
        let mut c = codec();
        send(&mut c, "d1", "followUp", "same", Some(follow));
        send(&mut c, "d2", "steer", "same", Some(steer));
        let out = snapshot(&mut c, &["same"], &["same"]);
        assert!(accepted(&out).is_empty());
        assert!(
            matches!(&out[..], [Output::Event(AgentEvent::Queue(q))]
            if q.len() == 2 && !q[0].follow_up && q[0].origin == Some(steer)
            && q[1].follow_up && q[1].origin == Some(follow)),
            "{out:?}"
        );
        assert!(accepted(&receipt(&mut c, "d1", "queued")).is_empty());
        assert!(accepted(&receipt(&mut c, "d2", "queued")).is_empty());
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
                matches!(out.last(), Some(Output::QueueClearFailed(_))),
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
fn correlated_clear_can_precede_enqueue_receipt_without_losing_the_owner_text() {
    let mut c = codec();
    send(&mut c, "d1", "steer", "owner text", Some(Origin::Human));
    snapshot(&mut c, &["owner text"], &[]);
    clearing(&mut c, "d2");
    snapshot(&mut c, &[], &[]);
    let out = clear(&mut c, "d2", true, &["owner text"], &[]);
    assert_eq!(cleared_owner(&out), ["owner text"]);
    assert_eq!(accepted(&out), [("d1", false)]);
    receipt(&mut c, "d1", "queued");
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
    receipt(&mut c, "d2", "queued");
    snapshot(&mut c, &[], &["unrelated"]);
    snapshot(&mut c, &[], &[]);
    let out = user(&mut c, "unrelated");
    assert_eq!(accepted(&out), [("d2", true)]);
    assert_eq!(user_origin(&out), Some(Origin::Director));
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
        out.iter().any(|o| matches!(o, Output::QueueClearFailed(_))),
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
