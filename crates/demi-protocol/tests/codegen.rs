//! Opt-in generation checks: `cargo test -p demi-protocol --features codegen`.

use demi_protocol::{schema, ts};
use serde_json::{Value, json};
use std::path::Path;

/// A file in this checkout, refusing a test binary built from another one.
/// Cargo's freshness check is relative to the package and by mtime, so jj
/// workspaces sharing a `CARGO_TARGET_DIR` can run each other's binaries; the
/// snapshots would then compare another checkout's files.
fn checkout_file(relative: &str) -> std::path::PathBuf {
    let built = env!("CARGO_MANIFEST_DIR");
    if let Some(running) = std::env::var_os("CARGO_MANIFEST_DIR") {
        assert!(
            Path::new(&running) == Path::new(built),
            "this test binary was built from {built}, not {}: another checkout shares this CARGO_TARGET_DIR; use a separate one",
            Path::new(&running).display()
        );
    }
    Path::new(built).join(relative)
}

#[test]
fn schema_snapshot_is_current() {
    let path = checkout_file("../../schema/demi-protocol.schema.json");
    let fresh = schema::json();
    if std::env::var_os("DEMI_UPDATE_SCHEMA").is_some() {
        std::fs::write(&path, &fresh).unwrap();
    }
    let committed = std::fs::read_to_string(&path).unwrap_or_default();
    assert!(
        committed == fresh,
        "schema/demi-protocol.schema.json is stale; rerun with DEMI_UPDATE_SCHEMA=1 cargo test -p demi-protocol --features codegen"
    );
}

#[test]
fn typescript_snapshot_is_current() {
    let path = checkout_file("../../bridge/src/protocol.ts");
    let fresh = ts::typescript();
    if std::env::var_os("DEMI_UPDATE_SCHEMA").is_some() {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, &fresh).unwrap();
    }
    let committed = std::fs::read_to_string(&path).unwrap_or_default();
    assert!(
        committed == fresh,
        "bridge/src/protocol.ts is stale; rerun with DEMI_UPDATE_SCHEMA=1 cargo test -p demi-protocol --features codegen"
    );
}

#[test]
fn json_and_typescript_share_the_schema_value() {
    let value = schema::value();
    let parsed: Value = serde_json::from_str(&schema::json()).unwrap();
    assert_eq!(value, parsed);
    assert!(schema::json().ends_with('\n'));
    assert_eq!(ts::typescript(), ts::from_schema(&parsed));
}

#[test]
fn reserved_fields_remain_in_the_schema_and_typescript() {
    let schema = schema::value();
    let defs = &schema["$defs"];
    let row = &defs["AgentRow"];
    // Tolerant input can omit the reserved count, but it stays a numeric
    // property for senders that report it and old required-field clients.
    assert_eq!(row["properties"]["subagentsRunning"]["type"], "integer");
    assert_eq!(row["properties"]["subagentsRunning"]["default"], 0);
    assert!(
        !row["required"]
            .as_array()
            .unwrap()
            .contains(&json!("subagentsRunning"))
    );
    assert!(defs["ContextUsage"]["properties"]["autoCompactAt"].is_object());
    let ts = ts::typescript();
    assert!(ts.contains("subagentsRunning?: number;"));
    assert!(ts.contains("autoCompactAt?: number | null;"));

    // Demi metadata travels in ACP's open `_meta` map, not a standalone
    // generated bridge type; its typed Rust schema still keeps the link.
    let meta = schemars::schema_for!(demi_protocol::meta::DemiMeta);
    assert!(meta.as_value()["properties"]["parentToolCallId"].is_object());
}
