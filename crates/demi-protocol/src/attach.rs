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

/// Child exit details written by `attach-exec` and by the RPC shim.
///
/// `code` and `signal` expose the fields the daemon interprets. The original
/// JSON is retained for serialization so omitted vs null fields, extra shim
/// metadata, error-only receipts, and older/malformed receipts stay compatible.
#[derive(Debug, Clone, PartialEq)]
pub struct ExitReceipt {
    code: Option<i64>,
    signal: Option<String>,
    value: serde_json::Value,
}

impl ExitReceipt {
    /// A newly written helper receipt always has both keys, even when null.
    pub fn new(code: Option<i32>, signal: Option<String>) -> Self {
        Self::from_value(serde_json::json!({"code": code, "signal": signal}))
    }

    pub fn code(&self) -> Option<i64> {
        self.code
    }

    pub fn signal(&self) -> Option<&str> {
        self.signal.as_deref()
    }

    /// Return the original JSON, preserving legacy and extension fields.
    pub fn to_value(&self) -> serde_json::Value {
        self.value.clone()
    }

    fn from_value(value: serde_json::Value) -> Self {
        Self {
            code: value.get("code").and_then(serde_json::Value::as_i64),
            signal: value
                .get("signal")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned),
            value,
        }
    }
}

impl Serialize for ExitReceipt {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        self.value.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for ExitReceipt {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        serde_json::Value::deserialize(deserializer).map(Self::from_value)
    }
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
    fn attach_exec_contract_literals_are_stable() {
        assert_eq!(ATTACH_EXEC_COMMAND, "attach-exec");
        assert_eq!(ATTACH_EXEC_LOCK_FLAG, "--lock");
        assert_eq!(ATTACH_EXEC_EXIT_FLAG, "--exit");
        assert_eq!(ATTACH_EXEC_SEPARATOR, "--");
    }

    #[test]
    fn exit_receipt_keeps_null_omitted_and_error_only_shapes() {
        let written = ExitReceipt::new(None, None);
        assert_eq!(
            serde_json::to_string(&written).unwrap(),
            r#"{"code":null,"signal":null}"#
        );

        for wire in [
            json!({"code": 0}),
            json!({"code": null, "signal": null}),
            json!({"error": "old failure"}),
            json!({"code": null, "signal": "SIGTERM", "lastSeq": 4, "at": 10}),
            json!(null),
            json!([1, "legacy"]),
            json!("legacy"),
        ] {
            let receipt: ExitReceipt = serde_json::from_value(wire.clone()).unwrap();
            assert_eq!(receipt.to_value(), wire);
        }

        let legacy: ExitReceipt = serde_json::from_value(json!({"code": 0})).unwrap();
        assert_eq!(legacy.code(), Some(0));
        assert_eq!(legacy.signal(), None);
        let error_only: ExitReceipt =
            serde_json::from_value(json!({"error": "old failure"})).unwrap();
        assert_eq!(error_only.to_value(), json!({"error": "old failure"}));
    }
}
