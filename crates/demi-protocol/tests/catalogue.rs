//! Catalogue and generated-contract checks (the `codegen` feature, which tests enable).
#![cfg(feature = "codegen")]

use demi_protocol::daemon::method;
use demi_protocol::schema::{BRIDGE_METHODS, BRIDGE_NOTIFICATIONS};
use demi_protocol::workspace::ForgetWorkspaceResult;
use serde_json::json;
use std::collections::BTreeSet;

#[test]
fn catalogue_covers_connection_and_normal_server_handlers() {
    let catalogue = include_str!("../src/daemon/method.rs");
    let declared: BTreeSet<_> = catalogue
        .lines()
        .filter_map(|line| {
            let (constant, _) = line.trim().split_once(": \"")?;
            constant
                .chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
                .then_some(constant)
        })
        .collect();
    assert_eq!(declared.len(), method::ALL.len());
    let server = include_str!("../../demi-daemon/src/server.rs");
    let served: BTreeSet<_> = server
        .lines()
        .filter_map(|line| {
            line.trim()
                .strip_prefix("rpc_method::")?
                .split_once(" =>")
                .map(|(constant, _)| constant)
        })
        .collect();
    assert_eq!(
        declared, served,
        "every served method, including connection handlers, belongs in the catalogue"
    );
    assert!(
        server
            .lines()
            .all(|line| !(line.trim().starts_with('"') && line.contains(" =>"))),
        "do not add unregistered literal method arms"
    );
}

#[test]
fn shared_reader_contract_is_not_serialization_exact() {
    let reader = schemars::schema_for!(ForgetWorkspaceResult);
    let required = reader.as_value()["required"].as_array().unwrap();
    let writer = schemars::generate::SchemaSettings::default()
        .for_serialize()
        .into_generator()
        .into_root_schema_for::<ForgetWorkspaceResult>();
    let writer_required = writer.as_value()["required"].as_array().unwrap();
    assert!(!required.contains(&json!("cacheWarning")));
    assert!(writer_required.contains(&json!("cacheWarning")));
}

#[test]
fn generated_contract_keeps_nonobvious_success_shapes_and_constants() {
    let schema = demi_protocol::schema::value();
    let methods = &schema["x-daemon-methods"];
    assert_eq!(
        methods[method::AGENTS_SEND]["result"],
        json!({"$ref":"#/$defs/Disposition"})
    );
    assert_eq!(
        methods[method::AGENTS_RESULT]["result"],
        json!({"anyOf":[{"$ref":"#/$defs/AgentResult"},{"type":"null"}]})
    );
    let bridge: BTreeSet<_> = methods
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(bridge, BRIDGE_METHODS.iter().copied().collect());
    assert!(BRIDGE_METHODS.contains(&method::BRIDGE_ACK));
    assert!(BRIDGE_METHODS.contains(&method::DIRECTOR_PRIOR_SESSIONS));
    assert!(!BRIDGE_METHODS.contains(&method::DIRECTOR_FRESH));
    assert!(method::ALL.contains(&method::ARTIFACTS_REQUEST_REVISION));
    assert!(!BRIDGE_METHODS.contains(&method::ARTIFACTS_REQUEST_REVISION));
    assert!(method::ALL.contains(&method::ARTIFACTS_UNPUBLISH));
    assert!(!BRIDGE_METHODS.contains(&method::ARTIFACTS_UNPUBLISH));
    assert!(method::ALL.contains(&method::PROJECT_HANDBACK_QUIET));
    assert!(!BRIDGE_METHODS.contains(&method::PROJECT_HANDBACK_QUIET));
    assert!(method::ALL.contains(&method::PROJECT_TAKE_QUIET));
    assert!(!BRIDGE_METHODS.contains(&method::PROJECT_TAKE_QUIET));
    assert!(!method::ALL.contains(&"deliveries.ack"));
    assert!(!method::ALL.contains(&"requests.ack"));
    let pushed: BTreeSet<_> = schema["$defs"]["Notification"]["oneOf"]
        .as_array()
        .unwrap()
        .iter()
        .map(|branch| branch["properties"]["method"]["const"].as_str().unwrap())
        .collect();
    assert_eq!(pushed, BRIDGE_NOTIFICATIONS.iter().copied().collect());
    assert!(
        schema["$defs"].get("TranscriptPage").is_none(),
        "only bridge types"
    );
    let ts = demi_protocol::ts::typescript();
    assert!(ts.contains("export const MAX_WAIT_MS = 120000;"));
    assert!(ts.contains("export const RESULT_TEXT_CAP = 16384;"));
    assert!(ts.contains("export interface Empty { [key: string]: never }"));
}
