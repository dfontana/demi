//! Read-only MCP discovery: no server connections or authentication.
use super::*;

#[test]
fn mcp_catalog_merges_global_and_project_configs_without_connecting() {
    let mut world = World::new();
    let global = world.path("home/.pi/agent/mcp.json");
    fs::create_dir_all(global.parent().unwrap()).unwrap();
    fs::write(
        &global,
        r#"{"mcpServers":{"shared":{"command":"global"},"global-only":{"url":"https://global.invalid/mcp"}}}"#,
    ).unwrap();
    fs::write(
        world.path("work/.mcp.json"),
        r#"{"mcpServers":{"shared":{"url":"https://project.invalid/mcp"},"broken":{},"not-object":null}}"#,
    ).unwrap();
    world.start();
    let mut client = world.client();
    let entries = client.ok("mcp.catalog", json!({"cwd": world.path("work")}));
    let entries = entries.as_array().unwrap();
    assert_eq!(entries.len(), 4, "{entries:?}");
    let named = |name: &str| entries.iter().find(|entry| entry["name"] == name).unwrap();
    assert_eq!(named("global-only")["transport"], "http");
    assert_eq!(
        named("global-only")["source"],
        global.to_string_lossy().as_ref()
    );
    assert_eq!(named("shared")["transport"], "http", "project wins by name");
    assert_eq!(
        named("shared")["source"],
        world.path("work/.mcp.json").to_string_lossy().as_ref()
    );
    assert_eq!(named("broken")["transport"], "invalid");
    assert_eq!(named("not-object")["transport"], "invalid");
}
