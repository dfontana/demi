//! Profiles and the MCP catalog (DESIGN §10): `profiles.list` (M2-08) and
//! `mcp.catalog` (M2-09). Protocol 4 only defines the shapes.

use crate::agent::{HarnessId, McpSel};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// A profile's `workspace` key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProfileWorkspace {
    Isolated,
    Shared,
    /// The dispatching agent's workspace.
    Inherit,
}

/// One profile from `~/.pi/agent/agents/*.md`, as read. Absent keys are
/// absent here; resolution against dispatch, director and config defaults
/// happens at dispatch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProfileSummary {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The file it came from.
    pub source: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking: Option<String>,
    /// Pi's `--tools` allowlist.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<HarnessId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<ProfileWorkspace>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp: Option<McpSel>,
}

/// A profile file that could not be read; reported, not fatal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProfileError {
    pub source: PathBuf,
    pub message: String,
}

/// `profiles.list` result.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProfilesList {
    pub profiles: Vec<ProfileSummary>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<ProfileError>,
}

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
