use demi_adapters::pi::{Decoded, PiCodec};
use demi_protocol::{delivery::TurnStatus, ids::Timestamp};
use serde_json::{Value, json};

#[test]
fn settled_status_preserves_error_rate_limit_and_abort() {
    for (error, aborted, status) in [
        ("provider broke", false, TurnStatus::Error),
        ("429 quota", false, TurnStatus::RateLimited),
        ("429 quota", true, TurnStatus::Aborted),
    ] {
        let mut c = PiCodec::new("w1".into(), 1, "session", "/unused");
        decode(&mut c, json!({"type":"agent_start"}));
        decode(
            &mut c,
            json!({"type":"message_end", "message":{"role":"assistant", "content":[{"type":"text","text":"partial answer"}], "stopReason":"error", "errorMessage":error}}),
        );
        let output = decode(&mut c, json!({"type":"agent_settled", "aborted":aborted}));
        let result = output
            .iter()
            .find_map(|o| {
                if let Decoded::Settled(s) = o {
                    Some(s)
                } else {
                    None
                }
            })
            .unwrap();
        assert_eq!(result.status, status);
        assert_eq!(result.text, "partial answer");
    }
}

#[test]
fn settlement_uses_first_matching_rate_limit_error_for_all_outputs() {
    use demi_protocol::{
        acp::{NoticeSeverity, SessionUpdate},
        agent::RunStatus,
        event::AgentEvent,
    };

    let mut c = PiCodec::new("w1".into(), 1, "session", "/unused");
    decode(&mut c, json!({"type":"agent_start"}));
    for error in ["provider broke", "first 429", "later quota"] {
        decode(
            &mut c,
            json!({"type":"message_end", "message":{"role":"assistant", "stopReason":"error", "errorMessage":error}}),
        );
    }
    let output = decode(&mut c, json!({"type":"agent_settled", "aborted":false}));
    let [
        Decoded::Settled(settlement),
        Decoded::Event(AgentEvent::Update(SessionUpdate::Notice(notice))),
        Decoded::Event(AgentEvent::Status { status, detail }),
    ] = &output[..]
    else {
        panic!("unexpected settlement output: {output:?}");
    };
    assert_eq!(settlement.status, TurnStatus::RateLimited);
    assert_eq!(settlement.error.as_deref(), Some("first 429"));
    assert_eq!(notice.severity, NoticeSeverity::Error);
    assert_eq!(notice.title, "rate limited");
    assert_eq!(notice.description.as_deref(), Some("first 429"));
    assert_eq!(*status, RunStatus::RateLimited);
    assert_eq!(detail.as_deref(), Some("first 429"));
}

fn decode(c: &mut PiCodec, value: Value) -> Vec<Decoded> {
    c.decode(value.to_string().as_bytes(), Timestamp(42))
}
#[test]
fn settlement_is_final_text_and_aggregate_usage_not_agent_end_or_intermediate_retry() {
    let mut c = PiCodec::new("w1".into(), 1, "session", "/unused");
    decode(&mut c, json!({"type":"agent_start"}));
    for (text, input) in [("intermediate", 3), ("final ✓", 7)] {
        let out = decode(
            &mut c,
            json!({"type":"message_end", "message":{"role":"assistant", "content":[{"type":"text","text":text}], "usage":{"input":input,"output":2,"cacheRead":4,"cacheWrite":1,"cost":{"total":0.25}}, "stopReason":"stop"}}),
        );
        assert!(!out.iter().any(|o| matches!(o, Decoded::Settled(_))));
        assert!(
            !decode(&mut c, json!({"type":"agent_end"}))
                .iter()
                .any(|o| matches!(o, Decoded::Settled(_)))
        );
        decode(&mut c, json!({"type":"agent_start"}));
    }
    let out = decode(&mut c, json!({"type":"agent_settled","aborted":false}));
    let settled: Vec<_> = out
        .into_iter()
        .filter_map(|o| {
            if let Decoded::Settled(s) = o {
                Some(s)
            } else {
                None
            }
        })
        .collect();
    assert_eq!(settled.len(), 1);
    assert_eq!(settled[0].text, "final ✓");
    assert_eq!(settled[0].status, TurnStatus::Done);
    let usage = settled[0].usage.as_ref().unwrap();
    assert_eq!(
        (
            usage.input,
            usage.output,
            usage.cache_read,
            usage.cache_write
        ),
        (10, 4, 8, 2)
    );
    assert_eq!(usage.cost_usd, Some(0.5));
    assert_eq!(usage.at, Timestamp(42));
    decode(&mut c, json!({"type":"agent_start"}));
    let out = decode(&mut c, json!({"type":"agent_settled","aborted":true}));
    let s = out
        .iter()
        .find_map(|o| {
            if let Decoded::Settled(s) = o {
                Some(s)
            } else {
                None
            }
        })
        .unwrap();
    assert_eq!(s.status, TurnStatus::Aborted);
    assert!(s.text.is_empty());
    assert!(s.usage.is_none());
}
