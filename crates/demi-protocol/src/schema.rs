//! JSON Schema export. `schema/demi-protocol.schema.json` is generated from
//! here, and the bridge's TypeScript types from that ([`crate::ts`]).
//!
//! Both cover only what `demi-bridge` uses: the methods in [`BRIDGE_METHODS`],
//! the notifications in [`BRIDGE_NOTIFICATIONS`], and the types they reach.
//! The daemon, CLI and TUI share the Rust types directly.

use std::collections::BTreeSet;

use crate::daemon::{Notification, method, notification};
use schemars::JsonSchema;
use serde_json::{Map, Value};

/// Daemon methods the bridge calls. Add one here before calling it from
/// `bridge/src`, then regenerate.
pub const BRIDGE_METHODS: &[&str] = &[
    method::HELLO,
    method::DIRECTOR_CREATE,
    method::DIRECTOR_PRIOR_SESSIONS,
    method::AGENTS_LIST,
    method::AGENTS_GET,
    method::AGENTS_RESOLVE,
    method::AGENTS_SPAWN,
    method::AGENTS_SEND,
    method::AGENTS_SEND_READY,
    method::AGENTS_CLEANUP_PLAN,
    method::AGENTS_RESULT,
    method::AGENTS_WAIT,
    method::AGENTS_STOP,
    method::AGENTS_REMOVE,
    method::REQUESTS_LIST,
    method::REQUESTS_RESPOND,
    method::BRIDGE_ACK,
    method::BRIDGE_PANEL_REPLY,
    method::BRIDGE_PANEL_SETTLE,
    method::BRIDGE_MODEL_SCOPE_REPLY,
    method::BRIDGE_REPORT_CHECK,
    method::BOARDS_THREADS,
    method::BOARDS_THREAD,
    method::BOARDS_POST,
    method::BOARDS_REPOS,
    method::BOARDS_REPO_THREADS,
    method::BOARDS_REPO_THREAD,
    method::BOARDS_REPO_POST,
    method::ARTIFACTS_PUBLISH,
    method::ARTIFACTS_LIST,
    method::ARTIFACTS_REMOVE,
];

/// Notifications the bridge handles; it ignores any other push.
pub const BRIDGE_NOTIFICATIONS: &[&str] = &[
    notification::LAGGED,
    notification::BRIDGE_CLAIM,
    notification::BRIDGE_MODEL_SCOPE,
    notification::BRIDGE_PANEL,
];

/// Root of the exported schema: the bridge's notification union. Its
/// methods are under `x-daemon-methods`.
#[expect(dead_code, reason = "the schema root field registers the union")]
#[derive(JsonSchema)]
struct DemiProtocol {
    notification: Notification,
}

fn schema() -> schemars::Schema {
    let mut generator = schemars::SchemaGenerator::default();
    let mut schema = generator.root_schema_for::<DemiProtocol>();
    let mut methods = crate::daemon::method::schemas(&mut generator);
    methods
        .as_object_mut()
        .expect("methods are an object")
        .retain(|wire, _| BRIDGE_METHODS.contains(&wire.as_str()));
    let mut defs = generator.take_definitions(true);
    defs["Notification"]["oneOf"]
        .as_array_mut()
        .expect("Notification is a oneOf")
        .retain(|branch| {
            let wire = branch["properties"]["method"]["const"].as_str();
            BRIDGE_NOTIFICATIONS.contains(&wire.expect("notification method"))
        });
    let reachable = reachable(&defs, &methods);
    defs.retain(|name, _| reachable.contains(name));
    schema.insert("$defs".into(), defs.into());
    schema.insert("x-daemon-methods".into(), methods);
    schema
}

/// `Notification` and the `$defs` entries it or `methods` reach by `$ref`.
fn reachable(defs: &Map<String, Value>, methods: &Value) -> BTreeSet<String> {
    fn refs(node: &Value, out: &mut Vec<String>) {
        match node {
            Value::Object(o) => {
                if let Some(name) = o
                    .get("$ref")
                    .and_then(Value::as_str)
                    .and_then(|r| r.strip_prefix("#/$defs/"))
                {
                    out.push(name.to_owned());
                }
                o.values().for_each(|v| refs(v, out));
            }
            Value::Array(a) => a.iter().for_each(|v| refs(v, out)),
            _ => {}
        }
    }
    let mut pending = vec!["Notification".to_owned()];
    refs(methods, &mut pending);
    let mut seen = BTreeSet::new();
    while let Some(name) = pending.pop() {
        if !seen.contains(&name) {
            refs(&defs[&name], &mut pending);
            seen.insert(name);
        }
    }
    seen
}

/// The schema as a JSON value, shared by the JSON and TypeScript exporters.
pub fn value() -> serde_json::Value {
    schema().into()
}

/// The schema as pretty JSON with a trailing newline.
pub fn json() -> String {
    // Preserve schemars' keyword ordering in the committed JSON snapshot.
    let mut out = serde_json::to_string_pretty(&schema()).expect("schema serializes");
    out.push('\n');
    out
}
