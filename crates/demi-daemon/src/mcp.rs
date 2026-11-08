//! Read-only inventory of the MCP configs understood by the owner's Pi MCP
//! extension. Cataloging never resolves credentials or connects to servers.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use demi_protocol::mcp::{McpCatalogEntry, McpTransport};
use serde_json::Value;

use crate::util::Result;

/// Merge the global MCP config with `<cwd>/.mcp.json`, with project entries
/// replacing global entries by name. Individual malformed server values stay
/// visible as `invalid`; unreadable or malformed config files return an error
/// that names the source rather than silently hiding it.
pub fn catalog(pi_agent_dir: &Path, cwd: &Path) -> Result<Vec<McpCatalogEntry>> {
    if !cwd.is_absolute() || !cwd.is_dir() {
        return Err(format!(
            "mcp.catalog cwd {} is not an absolute directory",
            cwd.display()
        ));
    }

    let mut entries = BTreeMap::new();
    for path in [pi_agent_dir.join("mcp.json"), cwd.join(".mcp.json")] {
        read_config(&path, &mut entries)?;
    }
    Ok(entries.into_values().collect())
}

fn read_config(path: &Path, entries: &mut BTreeMap<String, McpCatalogEntry>) -> Result<()> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(format!("read MCP config {}: {error}", path.display())),
    };
    let value: Value = serde_json::from_str(&text)
        .map_err(|error| format!("parse MCP config {}: {error}", path.display()))?;
    let root = value.as_object().ok_or_else(|| {
        format!(
            "parse MCP config {}: expected a JSON object",
            path.display()
        )
    })?;
    let Some(servers) = root.get("mcpServers") else {
        return Ok(());
    };
    let servers = servers.as_object().ok_or_else(|| {
        format!(
            "parse MCP config {}: `mcpServers` must be an object",
            path.display()
        )
    })?;

    for (name, definition) in servers {
        let transport = definition
            .as_object()
            .map(|definition| {
                if nonempty_string(definition.get("command")) {
                    McpTransport::Stdio
                } else if nonempty_string(definition.get("url")) {
                    McpTransport::Http
                } else {
                    McpTransport::Invalid
                }
            })
            .unwrap_or(McpTransport::Invalid);
        entries.insert(
            name.clone(),
            McpCatalogEntry {
                name: name.clone(),
                transport,
                source: PathBuf::from(path),
            },
        );
    }
    Ok(())
}

fn nonempty_string(value: Option<&Value>) -> bool {
    value
        .and_then(Value::as_str)
        .is_some_and(|value| !value.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_merges_sources_and_reports_invalid_server_entries() {
        let temp = tempfile::tempdir().unwrap();
        let agent_dir = temp.path().join("agent");
        let cwd = temp.path().join("project");
        std::fs::create_dir_all(&agent_dir).unwrap();
        std::fs::create_dir_all(&cwd).unwrap();
        let global = agent_dir.join("mcp.json");
        let project = cwd.join(".mcp.json");
        std::fs::write(
            &global,
            r#"{"mcpServers":{"shared":{"command":"old"},"global":{"url":"https://example.invalid/mcp"}}}"#,
        )
        .unwrap();
        std::fs::write(
            &project,
            r#"{"mcpServers":{"shared":{"url":"https://project.invalid/mcp"},"broken":{},"not-object":null}}"#,
        )
        .unwrap();

        let entries = catalog(&agent_dir, &cwd).unwrap();
        assert_eq!(
            entries
                .iter()
                .map(|entry| (entry.name.as_str(), entry.transport))
                .collect::<Vec<_>>(),
            [
                ("broken", McpTransport::Invalid),
                ("global", McpTransport::Http),
                ("not-object", McpTransport::Invalid),
                ("shared", McpTransport::Http),
            ]
        );
        assert_eq!(entries[1].source, global);
        assert_eq!(entries[3].source, project);
    }

    #[test]
    fn catalog_does_not_silently_hide_a_malformed_config_file() {
        let temp = tempfile::tempdir().unwrap();
        let agent_dir = temp.path().join("agent");
        let cwd = temp.path().join("project");
        std::fs::create_dir_all(&agent_dir).unwrap();
        std::fs::create_dir_all(&cwd).unwrap();
        let global = agent_dir.join("mcp.json");
        std::fs::write(&global, "{ broken").unwrap();

        let error = catalog(&agent_dir, &cwd).unwrap_err();
        assert!(error.contains(&global.display().to_string()), "{error}");
        assert!(error.contains("parse MCP config"), "{error}");

        std::fs::write(&global, r#"{"mcpServers":[]}"#).unwrap();
        let shape_error = catalog(&agent_dir, &cwd).unwrap_err();
        assert!(
            shape_error.contains(&global.display().to_string()),
            "{shape_error}"
        );
        assert!(
            shape_error.contains("`mcpServers` must be an object"),
            "{shape_error}"
        );
    }

    #[test]
    fn catalog_requires_an_absolute_existing_cwd() {
        let temp = tempfile::tempdir().unwrap();
        assert!(catalog(temp.path(), Path::new("relative")).is_err());
        assert!(catalog(temp.path(), &temp.path().join("missing")).is_err());
    }
}
