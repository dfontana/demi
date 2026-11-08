//! Display-only Pi entry hydration. `get_entries` is append order, not branch
//! order: select the raw parent chain from `leafId`, retaining pre-compaction
//! messages. Nothing here is ever submitted as Pi context.
use super::{Decoded, PiCodec};
use crate::driver::Hydration;
use demi_protocol::{
    acp::{
        CompactionStatus, CompactionUpdate, ContentBlock, MessageId, Notice, NoticeSeverity,
        SessionUpdate, TextContent,
    },
    event::{AgentEvent, TranscriptEntry},
    ids::{AgentId, Timestamp},
    transcript::Transcript,
};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::Path;

/// Walks back from `leafId`. Reaching `since` appends that suffix; with no
/// `since` (nothing was saved before the attach) the whole branch is
/// appended. Otherwise the user moved the leaf in Pi and typed there: append
/// the new branch after a notice.
pub fn hydrate_entries(
    id: AgentId,
    cwd: &Path,
    data: &Value,
    since: Option<&str>,
    at: Timestamp,
) -> Result<Hydration, String> {
    let entries = data["entries"]
        .as_array()
        .ok_or("get_entries: missing entries array")?;
    let by_id: HashMap<_, _> = entries
        .iter()
        .filter_map(|e| Some((e["id"].as_str()?, e)))
        .collect();
    let mut next = data["leafId"].as_str();
    let mut branch = Vec::new();
    while next != since {
        let Some(e) = next.and_then(|k| by_id.get(k)) else {
            break;
        };
        if branch.len() == entries.len() {
            return Err("get_entries: cyclic parent chain".into());
        }
        branch.push(*e);
        next = e["parentId"].as_str();
    }
    branch.reverse();
    let mut out = Vec::new();
    if next != since {
        out.push(TranscriptEntry {
            at,
            update: SessionUpdate::Notice(Notice::new(
                NoticeSeverity::Info,
                "branch changed in Pi",
            )),
        });
    }
    out.extend(normalize(id, cwd, &branch, at));
    Ok(Hydration { entries: out })
}

/// The id of the last complete entry line, or None before any is saved.
pub fn entry_tail(bytes: &[u8]) -> Option<String> {
    let end = bytes.iter().rposition(|b| *b == b'\n')?;
    let line = bytes[..end].rsplit(|b| *b == b'\n').next()?;
    let r: Value = serde_json::from_slice(line).ok()?;
    if r["type"] == "session" {
        return None;
    }
    r["id"].as_str().map(str::to_owned)
}

fn normalize(id: AgentId, cwd: &Path, branch: &[&Value], at: Timestamp) -> Vec<TranscriptEntry> {
    let mut codec = PiCodec::new(id, 0, "hydrate", cwd);
    let mut transcript = Transcript::default();
    for e in branch {
        let key = e["id"].as_str().map(|id| format!("pi:{id}"));
        if e["type"] == "compaction" {
            let mut update =
                CompactionUpdate::new(key.unwrap_or_default(), CompactionStatus::Completed);
            if let Some(summary) = e["summary"].as_str() {
                update = update.summary(vec![ContentBlock::Text(TextContent::new(summary))]);
            }
            transcript.apply(at, &SessionUpdate::CompactionUpdate(update));
            continue;
        }
        if e["type"] == "custom_message" && e["display"] == true {
            let text = super::text::extract(&e["content"], |_| true, "");
            let title = e["customType"].as_str().unwrap_or("message");
            let notice = Notice::new(NoticeSeverity::Info, title).description(Some(text));
            transcript.apply(at, &SessionUpdate::Notice(notice));
            continue;
        }
        if e["type"] != "message" {
            continue;
        }
        let m = e["message"].clone();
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
                    if let Some(event) = event {
                        records
                            .push(json!({"type":"message_update", "assistantMessageEvent":event}));
                    }
                }
            }
        } else if m["role"] == "toolResult" {
            records.push(json!({"type":"tool_execution_end", "toolCallId":m["toolCallId"], "toolName":m["toolName"], "isError":m["isError"], "result":{"content":m["content"], "details":m["details"]}}));
        }
        records.push(json!({"type":"message_end", "message":m}));
        for r in records {
            for d in codec.decode_value(r, time) {
                if let Decoded::Event(AgentEvent::Update(mut u)) = d {
                    match &mut u {
                        SessionUpdate::UserMessageChunk(c)
                        | SessionUpdate::AgentMessageChunk(c)
                        | SessionUpdate::AgentThoughtChunk(c) => {
                            if let Some(key) = &key {
                                c.message_id = Some(MessageId::new(key.clone()));
                            }
                        }
                        _ => {}
                    }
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
    transcript.entries().to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;
    fn entry(id: &str, parent: Value, message: Value) -> Value {
        json!({"type":"message", "id":id,"parentId":parent,"message":message})
    }
    fn user(id: &str, parent: Value, text: &str) -> Value {
        entry(id, parent, json!({"role":"user","content":text}))
    }
    fn read(data: Value, since: Option<&str>) -> Hydration {
        hydrate_entries(
            AgentId::from("a"),
            Path::new("/repo"),
            &data,
            since,
            Timestamp(1),
        )
        .unwrap()
    }
    fn text(h: &Hydration) -> String {
        serde_json::to_string(&h.entries).unwrap()
    }
    #[test]
    fn raw_branch_keeps_pre_compaction_text_thought_and_tools() {
        let data = json!({"entries":[
            user("u", Value::Null, "hello"),
            entry("a", json!("u"), json!({"role":"assistant","content":[{"type":"thinking","thinking":"hmm"},{"type":"text","text":"hi"},{"type":"toolCall","id":"t","name":"read","arguments":{"path":"a"}}]})),
            entry("t", json!("a"), json!({"role":"toolResult","toolCallId":"t","toolName":"read","isError":false,"content":[{"type":"text","text":"contents"}]})),
            {"type":"compaction","id":"c","parentId":"t","summary":"summary","firstKeptEntryId":"t"},
            {"type":"custom_message","id":"x","parentId":"c","customType":"ext","content":"from extension","display":true},
            user("abandoned", json!("u"), "wrong branch")], "leafId":"x"});
        let h = read(data, None);
        assert!(!matches!(&h.entries[0].update, SessionUpdate::Notice(_)));
        let s = text(&h);
        for expected in [
            "hello",
            "hmm",
            "hi",
            "contents",
            "completed",
            "compaction",
            "summary",
            "from extension",
        ] {
            assert!(s.contains(expected), "{s}");
        }
        assert!(!s.contains("wrong branch"));
        assert!(!s.contains("branch changed"));
        assert!(
            !h.entries.iter().any(|e| matches!(&e.update, SessionUpdate::UserMessageChunk(c) if serde_json::to_string(c).unwrap().contains("from extension")))
        );
    }
    #[test]
    fn since_appends_the_suffix_and_a_moved_leaf_adds_a_notice() {
        let delta = json!({"entries":[user("next", json!("leaf"), "new")],"leafId":"next"});
        let h = read(delta, Some("leaf"));
        assert_eq!(h.entries.len(), 1);
        assert!(
            read(json!({"entries":[],"leafId":"leaf"}), Some("leaf"))
                .entries
                .is_empty()
        );
        // Navigated to an older entry, then typed: the new entry's parent
        // precedes `since`.
        let moved = json!({"entries":[user("typed", json!("older"), "typed")],"leafId":"typed"});
        let h = read(moved, Some("leaf"));
        assert!(
            matches!(&h.entries[0].update, SessionUpdate::Notice(n) if n.title == "branch changed in Pi")
        );
        assert!(text(&h).contains("typed"));
    }
    #[test]
    fn decoded_values_match_bytes_and_expire_before_the_record() {
        use demi_protocol::interaction::CloseOutcome;

        let dialog =
            json!({"type":"extension_ui_request", "id":"q", "method":"input", "timeout":10});
        for record in [
            json!({"type":"extension_ui_request", "method":"notify", "message":"after expiry"}),
            json!({"type":"unknown", "payload":true}),
            json!({"type":7}),
            json!({"untyped":"record"}),
            json!([1, "two"]),
            json!("raw string"),
            json!(null),
        ] {
            let mut bytes = PiCodec::new(AgentId::from("a"), 1, "s", "/repo");
            let mut values = PiCodec::new(AgentId::from("a"), 1, "s", "/repo");
            assert_eq!(
                bytes.decode(&serde_json::to_vec(&dialog).unwrap(), Timestamp(1)),
                values.decode_value(dialog.clone(), Timestamp(1))
            );
            let decoded = values.decode_value(record.clone(), Timestamp(11));
            assert_eq!(
                bytes.decode(&serde_json::to_vec(&record).unwrap(), Timestamp(11)),
                decoded
            );
            assert!(matches!(
                &decoded[0],
                Decoded::Event(AgentEvent::InteractionClose {
                    outcome: CloseOutcome::Expired,
                    ..
                })
            ));
            if record["type"] == "extension_ui_request" {
                assert!(
                    matches!(&decoded[1], Decoded::Event(AgentEvent::Update(SessionUpdate::Notice(n))) if n.title == "after expiry")
                );
            } else {
                assert_eq!(decoded[1], Decoded::Event(AgentEvent::Raw(record)));
            }
            assert_eq!(decoded.len(), 2);
            assert_eq!(values.next_deadline(), None);
            assert!(values.expire(Timestamp(12)).is_empty());
        }
    }

    #[test]
    fn malformed_bytes_keep_lossy_raw_text_after_expiry() {
        use demi_protocol::interaction::CloseOutcome;

        for line in [b"not JSON".as_slice(), b"{\"type\":", b"\xff\xfe"] {
            let mut codec = PiCodec::new(AgentId::from("a"), 1, "s", "/repo");
            codec.decode_value(
                json!({"type":"extension_ui_request", "id":"q", "method":"input", "timeout":10}),
                Timestamp(1),
            );
            let decoded = codec.decode(line, Timestamp(11));
            assert_eq!(decoded.len(), 2);
            assert!(matches!(
                &decoded[0],
                Decoded::Event(AgentEvent::InteractionClose {
                    outcome: CloseOutcome::Expired,
                    ..
                })
            ));
            assert_eq!(
                decoded[1],
                Decoded::Event(AgentEvent::Raw(json!(String::from_utf8_lossy(line))))
            );
            assert_eq!(codec.next_deadline(), None);
        }
    }

    #[test]
    fn hydration_preserves_order_ids_times_and_distinct_text_semantics() {
        use demi_protocol::acp::{ContentChunk, ToolCallContent, ToolCallStatus};

        // Custom messages concatenate every string text field, unlike user
        // messages and tool results, which filter text blocks and join by LF.
        let blocks = json!([
            {"type":"text", "text":"first"},
            {"type":"other", "text":"middle"},
            {"text":"untyped"},
            {"type":"text", "text":""},
            {"type":"text", "text":"last"},
            {"type":"text", "text":3}
        ]);
        let h = read(
            json!({"entries":[
            entry("u", Value::Null, json!({"role":"user", "timestamp":10, "content":blocks})),
            entry("a", json!("u"), json!({"role":"assistant", "timestamp":20, "content":[
                {"type":"thinking", "thinking":"think"},
                {"type":"text", "text":"one"},
                {"type":"text", "text":"two"},
                {"type":"toolCall", "id":"t", "name":"read", "arguments":{"path":"a"}}
            ]})),
            entry("r", json!("a"), json!({"role":"toolResult", "timestamp":30, "toolCallId":"t", "toolName":"read", "content":blocks})),
            {"type":"compaction", "id":"c", "parentId":"r", "summary":"summary"},
            {"type":"custom_message", "id":"hidden", "parentId":"c", "display":false, "content":"hidden"},
            {"type":"custom_message", "id":"x", "parentId":"hidden", "display":true, "customType":"ext", "content":blocks},
            entry("fallback", json!("x"), json!({"role":"user", "timestamp":-1, "content":"fallback"}))
        ], "leafId":"fallback"}),
            None,
        );
        assert_eq!(h.entries.len(), 7);
        assert_eq!(
            h.entries.iter().map(|e| e.at).collect::<Vec<_>>(),
            [10, 20, 20, 20, 1, 1, 1].map(Timestamp)
        );
        let check_chunk = |chunk: &ContentChunk, id: &str, text: &str| {
            assert_eq!(chunk.message_id, Some(MessageId::new(id)));
            assert_eq!(chunk.content, ContentBlock::Text(TextContent::new(text)));
        };
        let SessionUpdate::UserMessageChunk(c) = &h.entries[0].update else {
            panic!("user")
        };
        check_chunk(c, "pi:u", "first\n\nlast");
        let SessionUpdate::AgentThoughtChunk(c) = &h.entries[1].update else {
            panic!("thought")
        };
        check_chunk(c, "pi:a", "think");
        let SessionUpdate::AgentMessageChunk(c) = &h.entries[2].update else {
            panic!("assistant")
        };
        check_chunk(c, "pi:a", "onetwo");
        let SessionUpdate::ToolCall(t) = &h.entries[3].update else {
            panic!("tool")
        };
        assert_eq!(t.tool_call_id.to_string(), "t");
        assert_eq!(t.status, ToolCallStatus::Completed);
        assert!(
            matches!(&t.content[0], ToolCallContent::Content(c) if c.content == ContentBlock::Text(TextContent::new("first\n\nlast")))
        );
        let SessionUpdate::CompactionUpdate(c) = &h.entries[4].update else {
            panic!("compaction")
        };
        assert_eq!(c.compaction_id.to_string(), "pi:c");
        assert_eq!(c.status, CompactionStatus::Completed);
        let SessionUpdate::Notice(n) = &h.entries[5].update else {
            panic!("custom message")
        };
        assert_eq!(n.title, "ext");
        assert_eq!(n.description.as_deref(), Some("firstmiddleuntypedlast"));
        let SessionUpdate::UserMessageChunk(c) = &h.entries[6].update else {
            panic!("fallback")
        };
        check_chunk(c, "pi:fallback", "fallback");
    }

    #[test]
    fn tail_is_the_last_complete_entry() {
        assert_eq!(entry_tail(b""), None);
        assert_eq!(entry_tail(b"{\"type\":\"session\",\"id\":\"s\"}\n"), None);
        let file = b"{\"type\":\"session\",\"id\":\"s\"}\n{\"type\":\"message\",\"id\":\"a\"}\n{\"type\":\"mess";
        assert_eq!(entry_tail(file).as_deref(), Some("a"));
    }
}
