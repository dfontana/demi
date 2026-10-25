//! Normalize Pi's own `get_messages` branch snapshot, without parsing its tree.
//! Only this adapter module knows the Pi message shapes.
use super::{Decoded, PiCodec};
use demi_protocol::{
    event::AgentEvent,
    event::TranscriptEntry,
    ids::{AgentId, Timestamp},
    transcript::Transcript,
};
use serde_json::{Value, json};
use std::path::Path;

pub fn hydrate_messages(
    id: AgentId,
    launch: u32,
    cwd: &Path,
    data: &Value,
    at: Timestamp,
) -> Result<Vec<TranscriptEntry>, String> {
    let messages = data["messages"]
        .as_array()
        .ok_or("get_messages: missing messages array")?;
    let mut codec = PiCodec::new(id, launch, "hydrate", cwd);
    let mut transcript = Transcript::default();
    for m in messages {
        let time = m["timestamp"].as_u64().map(Timestamp).unwrap_or(at);
        let mut records = vec![json!({"type":"message_start", "message":m})];
        if m["role"] == "assistant" {
            if let Some(blocks) = m["content"].as_array() {
                for b in blocks {
                    let event = match b["type"].as_str() {
                        Some("text") => Some(json!({"type":"text_delta","delta":b["text"]})),
                        Some("thinking") => {
                            Some(json!({"type":"thinking_delta","delta":b["thinking"]}))
                        }
                        Some("toolCall") => {
                            records.push(json!({"type":"message_update", "assistantMessageEvent":{"type":"toolcall_start", "id":b["id"], "toolName":b["name"]}}));
                            Some(json!({"type":"toolcall_end", "toolCall":b}))
                        }
                        _ => None,
                    };
                    if let Some(e) = event {
                        records.push(json!({"type":"message_update", "assistantMessageEvent":e}));
                    }
                }
            }
        } else if m["role"] == "toolResult" {
            records.push(json!({"type":"tool_execution_end", "toolCallId":m["toolCallId"], "toolName":m["toolName"], "isError":m["isError"], "result":{"content":m["content"], "details":m["details"]}}));
        }
        records.push(json!({"type":"message_end", "message":m}));
        for r in records {
            for d in codec.decode(r.to_string().as_bytes(), time) {
                if let Decoded::Event(AgentEvent::Update(u)) = d {
                    transcript.apply(time, &u);
                }
            }
        }
    }
    for e in codec.finish() {
        if let AgentEvent::Update(u) = e {
            transcript.apply(at, &u);
        }
    }
    Ok(transcript.entries().to_vec())
}

/// Fallback drift candidates must contain a non-empty saved Pi message, not
/// merely a freshly created session header. No tree selection happens here.
pub fn session_has_messages(bytes: &[u8]) -> bool {
    bytes
        .split(|b| *b == b'\n')
        .filter_map(|l| serde_json::from_slice::<Value>(l).ok())
        .any(|r| {
            r["type"] == "message"
                && r["message"]["content"]
                    .as_array()
                    .is_some_and(|a| !a.is_empty())
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn hydrates_text_thought_tool_and_user() {
        let data = json!({"messages":[{"role":"user","content":"hello"},
            {"role":"assistant","content":[{"type":"thinking","thinking":"hmm"},{"type":"text","text":"hi"},{"type":"toolCall","id":"t","name":"read","arguments":{"path":"a"}}]},
            {"role":"toolResult","toolCallId":"t","toolName":"read","isError":false,"content":[{"type":"text","text":"contents"}]}]});
        let entries = hydrate_messages(
            AgentId::from("a"),
            2,
            Path::new("/repo"),
            &data,
            Timestamp(1),
        )
        .unwrap();
        let s = serde_json::to_string(&entries).unwrap();
        for expected in ["hello", "hmm", "hi", "contents", "completed"] {
            assert!(s.contains(expected), "{s}");
        }
    }
}
