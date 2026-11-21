//! Identifiers and timestamps.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

macro_rules! string_id {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema)]
        #[serde(transparent)]
        pub struct $name(pub String);

        impl From<&str> for $name {
            fn from(s: &str) -> Self {
                Self(s.to_owned())
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(&self.0)
            }
        }
    };
}

string_id!(
    /// A ULID assigned by demid; stable for the agent's whole life.
    AgentId
);
string_id!(
    /// A workspace row id.
    WorkspaceId
);
string_id!(
    /// A durable owner-defined feature review id.
    FeatureId
);
string_id!(
    /// An immutable review item id.
    ReviewItemId
);
string_id!(
    /// An inbox request id assigned by demid (not the harness's native id).
    RequestId
);
string_id!(
    /// A result-delivery row id assigned by demid (DESIGN §5 Result delivery).
    DeliveryId
);

/// Milliseconds since the Unix epoch.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(transparent)]
pub struct Timestamp(pub u64);

/// Position of an event in an agent's history: launch number, the shim log
/// record within that launch, then the event's index among those the record
/// decoded to (one record can yield several events). Replay is
/// at-least-once; consumers dedupe by cursor.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
pub struct Cursor {
    pub launch: u32,
    pub seq: u64,
    pub idx: u32,
}
