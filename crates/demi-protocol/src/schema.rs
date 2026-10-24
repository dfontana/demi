//! JSON Schema export. `schema/demi-protocol.schema.json` is generated from
//! here and is the input for the bridge's TypeScript types.

use crate::agent::{AgentRow, SpawnSpec};
use crate::daemon::{DaemonInfo, Hello};
use crate::event::{EventEnvelope, TranscriptEntry};
use crate::interaction::{InteractionRequest, InteractionResponse};
use schemars::JsonSchema;

/// Root of the exported schema; one field per top-level wire type.
#[allow(dead_code)]
#[derive(JsonSchema)]
#[serde(rename_all = "camelCase")]
struct DemiProtocol {
    hello: Hello,
    daemon_info: DaemonInfo,
    spawn_spec: SpawnSpec,
    agent_row: AgentRow,
    event_envelope: EventEnvelope,
    transcript_entry: TranscriptEntry,
    interaction_request: InteractionRequest,
    interaction_response: InteractionResponse,
}

/// The schema as pretty JSON with a trailing newline.
pub fn json() -> String {
    let schema = schemars::schema_for!(DemiProtocol);
    let mut out = serde_json::to_string_pretty(&schema).expect("schema serializes");
    out.push('\n');
    out
}
