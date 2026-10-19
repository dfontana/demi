//! Host-neutral, explicitly granted native read operations. A host object alone is not authority.
use std::sync::atomic::AtomicBool;

use serde::Deserialize;
use serde_json::json;

use crate::provider::{ProposedToolCall, ProviderResponse, ToolDefinition};

pub const MAX_OUTPUT_BYTES: usize = 16 * 1024;
pub const MAX_PROPOSAL_BYTES: usize = 4096;
// Preserve validated JSON lexemes: numeric canonicalization can expand far
// beyond 2x. The transcript serialization can at most double the original JSON's
// quotes/backslashes (raw JSON whitespace needs at most 2x too). 36 KiB covers
// 2 * 16 KiB plus wrapper and an actual escaped 128-byte call ID.
pub const MAX_RESULT_MESSAGE_BYTES: usize = 36 * 1024;

pub(crate) fn valid_proposal(response: &ProviderResponse) -> bool {
    response.tool_calls.len() == 1
        && !response.text.trim().is_empty()
        && !response.text.contains('\0')
        && response.tool_calls[0].id.len() <= 128
        && !response.tool_calls[0].id.is_empty()
        && !response.tool_calls[0].id.chars().any(char::is_control)
        && serde_json::to_vec(response).is_ok_and(|bytes| bytes.len() <= MAX_PROPOSAL_BYTES)
}

pub trait NativeToolHost: Send + Sync + 'static {
    /// Called only on a bounded blocking worker. Scope is resolved by the Store, never the model.
    fn execute(
        &self,
        scope: &str,
        invocation_id: &str,
        call: &ProposedToolCall,
        cancelled: &AtomicBool,
    ) -> NativeToolResult;
}

#[derive(Debug, Clone)]
pub enum NativeToolResult {
    /// Serialized bounded JSON containing untrusted data.
    Output(String),
    Error(NativeToolError),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeToolError {
    Denied,
    InvalidArguments,
    Cancelled,
    Limit,
    Unavailable,
    Permission,
    Io,
}

pub(crate) fn is_read(name: &str) -> bool {
    matches!(name, "read_file" | "list_files" | "search")
}

pub(crate) fn definitions() -> Vec<ToolDefinition> {
    [
        ("read_file", "Read a bounded workspace file", r#"{"type":"object","additionalProperties":false,"properties":{"path":{"type":"string"},"max_bytes":{"type":"integer","minimum":1,"maximum":65536}},"required":["path","max_bytes"]}"#),
        ("list_files", "List confined workspace files", r#"{"type":"object","additionalProperties":false,"properties":{"path":{"type":"string"},"max_depth":{"type":"integer","minimum":0,"maximum":8}},"required":["path","max_depth"]}"#),
        ("search", "Literal confined workspace search", r#"{"type":"object","additionalProperties":false,"properties":{"path":{"type":"string"},"query":{"type":"string"},"max_depth":{"type":"integer","minimum":0,"maximum":8},"max_hits":{"type":"integer","minimum":1,"maximum":64}},"required":["path","query","max_depth","max_hits"]}"#),
    ].into_iter().map(|(name,description,parameters_json)| ToolDefinition { name:name.into(), description:description.into(), parameters_json:parameters_json.into() }).collect()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadFile {
    path: String,
    max_bytes: usize,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListFiles {
    path: String,
    max_depth: usize,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Search {
    path: String,
    query: String,
    max_depth: usize,
    max_hits: usize,
}

pub(crate) fn valid(call: &ProposedToolCall) -> bool {
    if call.arguments_json.len() > 2048 {
        return false;
    }
    let path_ok = |path: &str| path.len() <= 1024 && !path.contains('\0');
    match call.name.as_str() {
        "read_file" => serde_json::from_str::<ReadFile>(&call.arguments_json)
            .is_ok_and(|a| path_ok(&a.path) && (1..=65536).contains(&a.max_bytes)),
        "list_files" => serde_json::from_str::<ListFiles>(&call.arguments_json)
            .is_ok_and(|a| path_ok(&a.path) && a.max_depth <= 8),
        "search" => serde_json::from_str::<Search>(&call.arguments_json).is_ok_and(|a| {
            path_ok(&a.path)
                && !a.query.is_empty()
                && a.query.len() <= 512
                && !a.query.contains('\0')
                && a.max_depth <= 8
                && (1..=64).contains(&a.max_hits)
        }),
        _ => false,
    }
}

pub(crate) fn result_text(result: NativeToolResult, call_id: &str) -> String {
    match result {
        NativeToolResult::Output(output) if output.len() <= MAX_OUTPUT_BYTES => {
            if serde_json::from_str::<serde_json::Value>(&output).is_err() {
                return json!({"error":"limit"}).to_string();
            }
            // Interpolate only after validating the entire JSON value. Keep its
            // original representation so short exponents cannot expand the budget.
            let wrapped = format!("{{\"untrusted\":true,\"data\":{output}}}");
            // Account for the *actual* provider call identity and both escaping
            // layers. Never return partial success on invalid/oversized host data.
            if json!({"call_id":call_id,"text":wrapped}).to_string().len() > MAX_RESULT_MESSAGE_BYTES {
                json!({"error":"limit"}).to_string()
            } else { wrapped }
        },
        NativeToolResult::Output(_) => json!({"error":"limit"}).to_string(),
        NativeToolResult::Error(error) => json!({"error":match error {
            NativeToolError::Denied => "denied", NativeToolError::InvalidArguments => "invalid_arguments",
            NativeToolError::Cancelled => "cancelled", NativeToolError::Limit => "limit", NativeToolError::Unavailable => "unavailable", NativeToolError::Permission => "permission", NativeToolError::Io => "io",
        }}).to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn call(name: &str, json: &str) -> ProposedToolCall {
        ProposedToolCall {
            id: "id".into(),
            name: name.into(),
            arguments_json: json.into(),
        }
    }
    #[test]
    fn strict_read_schemas_and_scope_forgery() {
        assert_eq!(definitions().len(), 3);
        assert!(valid(&call(
            "read_file",
            r#"{"path":"a","max_bytes":1024}"#
        )));
        assert!(valid(&call("list_files", r#"{"path":"","max_depth":0}"#)));
        assert!(valid(&call(
            "search",
            r#"{"path":"","query":"literal","max_depth":8,"max_hits":64}"#
        )));
        for (name, args) in [
            (
                "read_file",
                r#"{"path":"a","max_bytes":1024,"scope":"forged"}"#,
            ),
            ("read_file", r#"{"path":"a","max_bytes":65537}"#),
            ("read_file", r#"{"path":"a","path":"b","max_bytes":1}"#),
            ("list_files", r#"{"path":"","max_depth":9}"#),
            (
                "search",
                r#"{"path":"","query":"","max_depth":0,"max_hits":1}"#,
            ),
        ] {
            assert!(!valid(&call(name, args)), "{name}: {args}");
        }
    }
}
