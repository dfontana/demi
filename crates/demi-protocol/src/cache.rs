//! Owner-facing cache inventory and pruning API (DESIGN §4).

use std::path::PathBuf;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Whether a cache scope belongs to a registered Demi workspace or an
/// external jj checkout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CacheKind {
    Workspace,
    Checkout,
}

/// One managed cache scope. Blockers explain why an explicit prune cannot
/// currently proceed; `pending` reports a recorded prune intent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CacheEntry {
    pub scope_id: String,
    pub path: PathBuf,
    /// The registered workspace or external checkout this scope belongs to.
    pub source_root: PathBuf,
    pub kind: CacheKind,
    pub allocated_bytes: Option<u64>,
    pub blockers: Vec<String>,
    pub pending: bool,
}

/// Inventory of managed cache scopes. Clients ignore extra inventory metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CacheListResult {
    pub entries: Vec<CacheEntry>,
}

/// Request to preview a cache prune, or explicitly apply it. Omitting `apply`
/// is safe and defaults to preview only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CachePruneParams {
    pub scope_id: String,
    #[serde(default, skip_serializing_if = "crate::is_default")]
    pub apply: bool,
}

/// Result of a cache prune preview or application.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CachePruneResult {
    pub entry: CacheEntry,
    pub removed: bool,
}

#[cfg(test)]
mod tests {
    use super::{CacheListResult, CachePruneParams};
    use serde_json::json;

    #[test]
    fn inventory_ignores_extra_metadata_but_only_emits_entries() {
        let inventory: CacheListResult =
            serde_json::from_value(json!({"entries": [], "extra": []})).unwrap();
        assert_eq!(
            serde_json::to_value(inventory).unwrap(),
            json!({"entries": []})
        );
        assert!(serde_json::from_value::<CacheListResult>(json!({})).is_err());
    }

    #[test]
    fn omitted_apply_is_a_preview() {
        let params: CachePruneParams =
            serde_json::from_value(json!({"scopeId": "scope-1"})).unwrap();
        assert!(!params.apply);
        assert_eq!(
            serde_json::to_value(params).unwrap(),
            json!({"scopeId": "scope-1"})
        );
    }
}
