//! Attach lease API. Detaching the terminal does NOT release the writer lease.

use crate::ids::{AgentId, Timestamp};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf};

/// `demi attach-exec` subcommand and its private argv contract.
pub const ATTACH_EXEC_COMMAND: &str = "attach-exec";
pub const ATTACH_EXEC_LOCK_FLAG: &str = "--lock";
pub const ATTACH_EXEC_EXIT_FLAG: &str = "--exit";
pub const ATTACH_EXEC_SEPARATOR: &str = "--";

/// Child exit details written by `attach-exec` and by the RPC shim. A new
/// receipt always has both keys, even when null. Reading is lenient: a
/// missing or mistyped `code`/`signal` reads as absent, and other fields
/// (the shim's `lastSeq`/`at`, an older `error`) are kept as they were.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ExitReceipt {
    #[serde(default, deserialize_with = "lenient")]
    pub code: Option<i64>,
    #[serde(default, deserialize_with = "lenient")]
    pub signal: Option<String>,
    #[serde(flatten)]
    pub other: serde_json::Map<String, serde_json::Value>,
}

impl ExitReceipt {
    pub fn new(code: Option<i32>, signal: Option<String>) -> Self {
        Self {
            code: code.map(i64::from),
            signal,
            other: serde_json::Map::new(),
        }
    }
}

/// `None` for a value of the wrong type rather than a decode error.
fn lenient<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::de::DeserializeOwned,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(value).ok())
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AttachBeginParams {
    pub id: AgentId,
    /// Interrupt the current turn (including open dialogs). Otherwise wait.
    #[serde(default)]
    pub force: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AttachEndParams {
    pub id: AgentId,
    pub lease_id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LeaseState {
    Releasing,
    Attached,
    Resuming,
    Completed,
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AttachStatus {
    pub lease_id: String,
    pub state: LeaseState,
    pub zmx_session: String,
    pub started_at: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<String>,
}

/// Execute this command with inherited terminal stdio, after suspending the UI.
/// Apply `env`, and explicitly remove EVERY key in `unsetEnv`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AttachResult {
    pub lease_id: String,
    pub argv: Vec<String>,
    pub cwd: PathBuf,
    pub env: BTreeMap<String, String>,
    pub unset_env: Vec<String>,
    pub zmx_session: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn exit_receipts_read_leniently_and_keep_other_fields() {
        let written = ExitReceipt::new(None, None);
        assert_eq!(
            serde_json::to_string(&written).unwrap(),
            r#"{"code":null,"signal":null}"#
        );

        let shim: ExitReceipt = serde_json::from_value(
            json!({"code": null, "signal": "SIGTERM", "lastSeq": 4, "at": 10}),
        )
        .unwrap();
        assert_eq!((shim.code, shim.signal.as_deref()), (None, Some("SIGTERM")));
        assert_eq!(
            serde_json::to_value(&shim).unwrap(),
            json!({"code": null, "signal": "SIGTERM", "lastSeq": 4, "at": 10})
        );

        let legacy: ExitReceipt = serde_json::from_value(json!({"code": 0})).unwrap();
        assert_eq!((legacy.code, legacy.signal), (Some(0), None));
        let mistyped: ExitReceipt =
            serde_json::from_value(json!({"code": "legacy", "signal": 7})).unwrap();
        assert_eq!((mistyped.code, mistyped.signal), (None, None));
        let error_only: ExitReceipt =
            serde_json::from_value(json!({"error": "old failure"})).unwrap();
        assert_eq!(error_only.other["error"], "old failure");
    }
}
