//! The MCP catalog (DESIGN §10): `mcp.catalog` (M2-09).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// `mcp.catalog`: the servers a launch in `cwd` could select. Returns
/// `[McpCatalogEntry]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct McpCatalogParams {
    pub cwd: PathBuf,
}

/// How a server is reached, as the owner's `mcp` extension classifies it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum McpTransport {
    Stdio,
    Http,
    /// The definition has neither a command nor a URL.
    Invalid,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct McpCatalogEntry {
    pub name: String,
    pub transport: McpTransport,
    /// The config file that defines it (`~/.pi/agent/mcp.json` or
    /// `<cwd>/.mcp.json`; the project file wins).
    pub source: PathBuf,
}
