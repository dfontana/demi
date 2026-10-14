//! Synchronous native read-tool adapter (DMI-008).
//!
//! Scope bindings are selected by trusted host code and become immutable once the host is
//! built. Provider-supplied names and arguments select only an operation within the pinned
//! `ReadOnly` capability; they cannot choose a root, scope, grant, or policy. The owner must
//! preserve each scope's root/policy identity when rebuilding a host after restart, and use a
//! new opaque scope when changing either; separate hosts do not share a rebinding registry.
use std::collections::HashMap;
use std::sync::atomic::AtomicBool;

use demi_core::native::{
    MAX_OUTPUT_BYTES as MAX_SERIALIZED_REPLY_BYTES, NativeToolError, NativeToolHost,
    NativeToolResult,
};
use demi_core::provider::ProposedToolCall;
use serde::Deserialize;

use crate::readonly::{Error as ReadError, ReadOnly, Request};

const MAX_ARGUMENT_BYTES: usize = 2 * 1024;

/// A scope registration failure that does not include the configured scope string.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScopeRegistrationError {
    InvalidScope,
    DuplicateScope,
}

/// Builder for a fixed set of opaque scope-to-capability bindings.
#[derive(Default)]
pub struct NativeReadHostBuilder {
    scopes: HashMap<String, ReadOnly>,
}

impl NativeReadHostBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a host-selected scope once within this builder. This rejects duplicate keys
    /// in this host only; it cannot detect a conflicting binding in another host instance.
    pub fn register_scope(
        &mut self,
        scope: impl Into<String>,
        read_only: ReadOnly,
    ) -> Result<&mut Self, ScopeRegistrationError> {
        let scope = scope.into();
        if scope.is_empty() || scope.len() > 128 || scope.chars().any(char::is_control) {
            return Err(ScopeRegistrationError::InvalidScope);
        }
        if self.scopes.contains_key(&scope) {
            return Err(ScopeRegistrationError::DuplicateScope);
        }
        self.scopes.insert(scope, read_only);
        Ok(self)
    }

    /// Consuming form convenient for static host configuration.
    pub fn with_scope(
        mut self,
        scope: impl Into<String>,
        read_only: ReadOnly,
    ) -> Result<Self, ScopeRegistrationError> {
        self.register_scope(scope, read_only)?;
        Ok(self)
    }

    /// Freeze registrations into an immutable execution host.
    pub fn build(self) -> NativeReadHost {
        NativeReadHost {
            scopes: self.scopes,
        }
    }
}

/// Native read adapter whose only authority is the immutable map provided at construction.
/// There is no mutable rebinding API; scope identity across distinct host instances and restarts
/// remains the trusted owner's responsibility.
pub struct NativeReadHost {
    scopes: HashMap<String, ReadOnly>,
}

impl NativeReadHost {
    /// Build a host with one explicit scope and pinned read capability.
    pub fn new(
        scope: impl Into<String>,
        read_only: ReadOnly,
    ) -> Result<Self, ScopeRegistrationError> {
        let mut builder = NativeReadHostBuilder::new();
        builder.register_scope(scope, read_only)?;
        Ok(builder.build())
    }

    /// Start multi-scope host configuration. The resulting host is immutable after `build`.
    pub fn builder() -> NativeReadHostBuilder {
        NativeReadHostBuilder::new()
    }
}

impl NativeToolHost for NativeReadHost {
    fn execute(
        &self,
        scope: &str,
        invocation_id: &str,
        call: &ProposedToolCall,
        cancelled: &AtomicBool,
    ) -> NativeToolResult {
        let Some(read_only) = self.scopes.get(scope) else {
            return NativeToolResult::Error(NativeToolError::Denied);
        };
        let request = match parse_request(call) {
            Ok(request) => request,
            Err(error) => return NativeToolResult::Error(error),
        };
        match read_only.execute(invocation_id, request, cancelled) {
            Ok(reply) => match serde_json::to_string(&reply) {
                Ok(output) if output.len() <= MAX_SERIALIZED_REPLY_BYTES => {
                    NativeToolResult::Output(output)
                }
                _ => NativeToolResult::Error(NativeToolError::Limit),
            },
            Err(error) => NativeToolResult::Error(map_read_error(error)),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadFileArguments {
    path: String,
    max_bytes: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListFilesArguments {
    path: String,
    max_depth: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SearchArguments {
    path: String,
    query: String,
    max_depth: usize,
    max_hits: usize,
}

fn parse_request(call: &ProposedToolCall) -> Result<Request, NativeToolError> {
    if call.arguments_json.len() > MAX_ARGUMENT_BYTES {
        return Err(NativeToolError::InvalidArguments);
    }
    match call.name.as_str() {
        "read_file" => {
            let args: ReadFileArguments = parse_arguments(&call.arguments_json)?;
            Ok(Request::ReadFile {
                path: args.path,
                max_bytes: args.max_bytes,
            })
        }
        "list_files" => {
            let args: ListFilesArguments = parse_arguments(&call.arguments_json)?;
            Ok(Request::ListFiles {
                path: args.path,
                max_depth: args.max_depth,
            })
        }
        "search" => {
            let args: SearchArguments = parse_arguments(&call.arguments_json)?;
            Ok(Request::Search {
                path: args.path,
                query: args.query,
                max_depth: args.max_depth,
                max_hits: args.max_hits,
            })
        }
        _ => Err(NativeToolError::Denied),
    }
}

fn parse_arguments<T: for<'de> Deserialize<'de>>(json: &str) -> Result<T, NativeToolError> {
    // Typed struct deserialization requires a JSON object, rejects duplicate fields, and
    // denies every unrecognized field (including operation/root/scope/grant overrides).
    serde_json::from_str(json).map_err(|_| NativeToolError::InvalidArguments)
}

fn map_read_error(error: ReadError) -> NativeToolError {
    match error {
        ReadError::InvalidArguments => NativeToolError::InvalidArguments,
        ReadError::Denied => NativeToolError::Denied,
        ReadError::Cancelled => NativeToolError::Cancelled,
        ReadError::Limit => NativeToolError::Limit,
        ReadError::Binary => NativeToolError::Unavailable,
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::Workspace;
    use std::{fs, sync::atomic::Ordering};

    fn read_only(root: &std::path::Path) -> ReadOnly {
        ReadOnly::new(Workspace::open(root).unwrap(), vec![], vec![]).unwrap()
    }

    fn call(name: &str, id: &str, args: &str) -> ProposedToolCall {
        ProposedToolCall {
            id: id.into(),
            name: name.into(),
            arguments_json: args.into(),
        }
    }

    fn invoke(
        host: &NativeReadHost,
        scope: &str,
        invocation_id: &str,
        call: &ProposedToolCall,
    ) -> NativeToolResult {
        host.execute(scope, invocation_id, call, &AtomicBool::new(false))
    }

    fn assert_error(result: NativeToolResult, expected: NativeToolError) {
        match result {
            NativeToolResult::Error(error) => assert_eq!(error, expected),
            NativeToolResult::Output(_) => panic!("expected native tool error {expected:?}"),
        }
    }

    #[test]
    fn explicit_scope_routes_read_list_and_literal_search_with_host_invocation_id() {
        let temp = tempfile::tempdir().unwrap();
        fs::create_dir(temp.path().join("src")).unwrap();
        fs::write(temp.path().join("src/lib.rs"), "fn answer() {}\n").unwrap();
        let host = NativeReadHost::new("opaque-scope", read_only(temp.path())).unwrap();

        let host_invocation_id = "native:host-issued-17";
        let model_call = call(
            "read_file",
            "provider-call:17",
            r#"{"path":"src/lib.rs","max_bytes":100}"#,
        );
        let result = invoke(&host, "opaque-scope", host_invocation_id, &model_call);
        let NativeToolResult::Output(output) = result else {
            panic!("read should succeed")
        };
        assert!(output.len() <= MAX_SERIALIZED_REPLY_BYTES);
        let reply: serde_json::Value = serde_json::from_str(&output).unwrap();
        assert_eq!(reply["invocation_id"], host_invocation_id);
        assert_ne!(
            reply["invocation_id"].as_str(),
            Some(model_call.id.as_str())
        );
        assert_eq!(reply["untrusted"], true);
        assert_eq!(reply["data"]["text"], "fn answer() {}\n");

        let listed = invoke(
            &host,
            "opaque-scope",
            "native:host-issued-list",
            &call("list_files", "list-1", r#"{"path":"","max_depth":1}"#),
        );
        let NativeToolResult::Output(listed) = listed else {
            panic!("list should succeed")
        };
        let listed: serde_json::Value = serde_json::from_str(&listed).unwrap();
        assert_eq!(listed["data"]["paths"][0], "src/lib.rs");

        let found = invoke(
            &host,
            "opaque-scope",
            "native:host-issued-search",
            &call(
                "search",
                "search-1",
                r#"{"path":"src","query":"answer","max_depth":0,"max_hits":4}"#,
            ),
        );
        let NativeToolResult::Output(found) = found else {
            panic!("search should succeed")
        };
        let found: serde_json::Value = serde_json::from_str(&found).unwrap();
        assert_eq!(found["data"]["hits"][0]["path"], "src/lib.rs");
        assert_eq!(found["data"]["hits"][0]["line"], 1);
    }

    #[test]
    fn missing_scopes_and_arbitrary_tool_names_are_denied_without_echoing_input() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join("known.txt"), "content").unwrap();
        let host = NativeReadHost::new("granted", read_only(temp.path())).unwrap();
        assert_error(
            invoke(
                &host,
                "absent",
                "native:missing-scope",
                &call("read_file", "id", r#"{"path":"known.txt","max_bytes":20}"#),
            ),
            NativeToolError::Denied,
        );
        let unknown_name = "read_file_with_override:/sensitive/path";
        assert_error(
            invoke(
                &host,
                "granted",
                "native:unknown-tool",
                &call(unknown_name, "id", "{\"secret\":\"private\"}"),
            ),
            NativeToolError::Denied,
        );
        let debug = format!(
            "{:?}",
            invoke(
                &host,
                "granted",
                "native:unknown-tool-debug",
                &call(unknown_name, "id", "{}")
            )
        );
        assert!(!debug.contains("sensitive"));
        assert!(!debug.contains("private"));
    }

    #[test]
    fn arguments_require_bounded_strict_objects_without_duplicate_or_authority_fields() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join("known.txt"), "content").unwrap();
        let host = NativeReadHost::new("scope", read_only(temp.path())).unwrap();
        for args in [
            "[]",
            "null",
            "{}",
            r#"{"path":"known.txt","path":"other.txt","max_bytes":20}"#,
            r#"{"path":"known.txt","max_bytes":20,"operation":"read_file"}"#,
            r#"{"path":"known.txt","max_bytes":20,"root":"/"}"#,
            r#"{"path":"known.txt","max_bytes":20,"scope":"elsewhere"}"#,
            r#"{"path":"known.txt","max_bytes":20,"grant":true}"#,
            r#"{"path":"known.txt","max_bytes":-1}"#,
            r#"{"path":"known.txt","max_bytes":20} {}"#,
        ] {
            let result = invoke(
                &host,
                "scope",
                "native:invalid-arguments",
                &call("read_file", "id", args),
            );
            assert!(
                matches!(
                    result,
                    NativeToolResult::Error(NativeToolError::InvalidArguments)
                ),
                "arguments must be rejected: {args}"
            );
        }
        let oversized = format!(
            r#"{{"path":"{}","max_bytes":20}}"#,
            "x".repeat(MAX_ARGUMENT_BYTES)
        );
        assert_error(
            invoke(
                &host,
                "scope",
                "native:oversized-arguments",
                &call("read_file", "id", &oversized),
            ),
            NativeToolError::InvalidArguments,
        );
    }

    #[test]
    fn duplicate_scope_registration_never_replaces_original_binding() {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        fs::write(first.path().join("value"), "original").unwrap();
        fs::write(second.path().join("value"), "replacement").unwrap();
        let mut builder = NativeReadHost::builder();
        builder
            .register_scope("same", read_only(first.path()))
            .unwrap();
        assert!(matches!(
            builder.register_scope("same", read_only(second.path())),
            Err(ScopeRegistrationError::DuplicateScope)
        ));
        let host = builder.build();
        let result = invoke(
            &host,
            "same",
            "native:duplicate-scope",
            &call("read_file", "id", r#"{"path":"value","max_bytes":32}"#),
        );
        let NativeToolResult::Output(result) = result else {
            panic!("original scope should remain usable")
        };
        assert!(result.contains("original"));
        assert!(!result.contains("replacement"));
        assert!(matches!(
            NativeReadHost::builder().with_scope("", read_only(first.path())),
            Err(ScopeRegistrationError::InvalidScope)
        ));
    }

    #[test]
    fn protected_paths_redaction_and_cancellation_remain_enforced() {
        let temp = tempfile::tempdir().unwrap();
        let secret = "synthetic-secret-token-value";
        fs::write(temp.path().join(".env"), "OUTSIDE=not-readable").unwrap();
        fs::write(
            temp.path().join("source.txt"),
            format!("visible\nTOKEN={secret}\n"),
        )
        .unwrap();
        let readonly = ReadOnly::new(
            Workspace::open(temp.path()).unwrap(),
            vec![],
            vec![secret.into()],
        )
        .unwrap();
        let host = NativeReadHost::new("scope", readonly).unwrap();
        assert_error(
            invoke(
                &host,
                "scope",
                "native:protected-path",
                &call("read_file", "id", r#"{"path":".env","max_bytes":50}"#),
            ),
            NativeToolError::Denied,
        );
        let NativeToolResult::Output(output) = invoke(
            &host,
            "scope",
            "native:read-source",
            &call(
                "read_file",
                "id",
                r#"{"path":"source.txt","max_bytes":200}"#,
            ),
        ) else {
            panic!("ordinary file read should succeed")
        };
        assert!(!output.contains(secret));
        assert!(output.contains("REDACTED"));
        assert!(!output.contains(".env"));

        let cancelled = AtomicBool::new(true);
        assert_error(
            host.execute(
                "scope",
                "native:cancelled-list",
                &call("list_files", "cancelled", r#"{"path":"","max_depth":1}"#),
                &cancelled,
            ),
            NativeToolError::Cancelled,
        );
        assert!(cancelled.load(Ordering::Relaxed));
    }
}
