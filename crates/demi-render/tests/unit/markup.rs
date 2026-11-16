//! The renderer reads back exactly what the envelope writers write.
use super::{Kind, envelopes};
use demi_protocol::delivery::Delivery;
use demi_protocol::envelope;
use demi_protocol::ids::AgentId;
use demi_protocol::interaction::RoutedRequest;

/// Each golden case's name and its `key` input list, decoded as `Vec<T>`.
macro_rules! golden {
    ($file:literal, $key:literal, $ty:ty) => {{
        let cases: Vec<serde_json::Value> =
            serde_json::from_str(include_str!(concat!("../../../../fixtures/golden/", $file)))
                .unwrap();
        cases.into_iter().map(|case| {
            let input: Vec<$ty> = serde_json::from_value(case[$key].clone()).unwrap();
            (case["name"].as_str().unwrap().to_owned(), input)
        })
    }};
}

#[test]
fn every_golden_envelope_parses_back_to_its_attributes() {
    for (name, input) in golden!("result-envelopes.json", "deliveries", Delivery) {
        let text = envelope::format_results(&input);
        let Some(parsed) = envelopes(&text) else {
            assert!(input.is_empty(), "{}", name);
            continue;
        };
        assert_eq!(parsed.len(), input.len(), "{}", name);
        for (env, v) in parsed.iter().zip(&input) {
            assert_eq!(env.kind, Kind::Result, "{}", name);
            assert_eq!(env.attr("id"), Some(v.worker_id.0.as_str()), "{}", name);
            assert_eq!(env.attr("name"), Some(v.worker_name.as_str()), "{}", name);
            assert_eq!(env.attr("status"), Some(v.status.as_str()), "{}", name);
        }
    }
    for (name, input) in golden!("request-envelopes.json", "requests", RoutedRequest) {
        let text = envelope::format_requests(&input);
        let Some(parsed) = envelopes(&text) else {
            assert!(input.is_empty(), "{}", name);
            continue;
        };
        assert_eq!(parsed.len(), input.len(), "{}", name);
        for (env, r) in parsed.iter().zip(&input) {
            assert_eq!(env.kind, Kind::Request, "{}", name);
            assert_eq!(env.attr("id"), Some(r.request.id.0.as_str()), "{}", name);
            assert_eq!(env.attr("agent"), Some(r.agent_name.as_str()), "{}", name);
        }
    }
    let text =
        envelope::format_agent_message("a<&\">", &AgentId("A1".into()), "hi\n</agent-message>");
    let parsed = envelopes(&text).unwrap();
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0].kind, Kind::Message);
    assert_eq!(parsed[0].attr("from"), Some("a<&\">"));
    assert_eq!(parsed[0].attr("id"), Some("A1"));
}
