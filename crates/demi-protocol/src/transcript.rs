//! Coalesces live updates into transcript entries (DESIGN §7): streamed
//! chunks merge by message id, tool calls absorb their updates, compactions
//! keep their latest state. The renderer draws only the entries.

use std::collections::HashMap;

use crate::acp::{ContentBlock, SessionUpdate, ToolCall};
use crate::event::TranscriptEntry;
use crate::ids::Timestamp;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Key {
    User(String),
    Agent(String),
    Thought(String),
    Tool(String),
    Compaction(String),
}

#[derive(Debug, Clone, Default)]
pub struct Transcript {
    entries: Vec<TranscriptEntry>,
    index: HashMap<Key, usize>,
}

impl Transcript {
    pub fn entries(&self) -> &[TranscriptEntry] {
        &self.entries
    }

    /// Applies one live update. Updates with no transcript meaning (usage,
    /// commands, session info) are ignored.
    pub fn apply(&mut self, at: Timestamp, update: &SessionUpdate) {
        match update {
            SessionUpdate::UserMessageChunk(c) => self.chunk(
                at,
                update,
                c.message_id.as_ref().map(|m| Key::User(m.to_string())),
            ),
            SessionUpdate::AgentMessageChunk(c) => self.chunk(
                at,
                update,
                c.message_id.as_ref().map(|m| Key::Agent(m.to_string())),
            ),
            SessionUpdate::AgentThoughtChunk(c) => self.chunk(
                at,
                update,
                c.message_id.as_ref().map(|m| Key::Thought(m.to_string())),
            ),
            SessionUpdate::ToolCall(t) => {
                let key = Key::Tool(t.tool_call_id.to_string());
                match self.index.get(&key) {
                    Some(&i) => self.entries[i].update = update.clone(),
                    None => self.push(Some(key), at, update.clone()),
                }
            }
            SessionUpdate::ToolCallUpdate(u) => {
                let key = Key::Tool(u.tool_call_id.to_string());
                match self.index.get(&key) {
                    Some(&i) => {
                        if let SessionUpdate::ToolCall(t) = &mut self.entries[i].update {
                            t.update(u.fields.clone());
                        }
                    }
                    // An update for a call we never saw starts one.
                    None => {
                        let mut t = ToolCall::new(u.tool_call_id.clone(), "");
                        t.update(u.fields.clone());
                        self.push(Some(key), at, SessionUpdate::ToolCall(t));
                    }
                }
            }
            SessionUpdate::CompactionUpdate(c) => {
                let key = Key::Compaction(c.compaction_id.to_string());
                match self.index.get(&key) {
                    Some(&i) => self.entries[i].update = update.clone(),
                    None => self.push(Some(key), at, update.clone()),
                }
            }
            SessionUpdate::Plan(_) | SessionUpdate::Notice(_) => {
                self.push(None, at, update.clone())
            }
            _ => {}
        }
    }

    /// Installs entries already coalesced (a `transcript.get` page) as they
    /// are. A key can repeat (a session shown again after a "new session"
    /// marker); later updates merge into its last occurrence.
    pub fn from_entries(entries: Vec<TranscriptEntry>) -> Transcript {
        let mut t = Transcript {
            entries,
            index: HashMap::new(),
        };
        t.reindex();
        t
    }

    /// Puts an earlier page's entries before these. A page boundary never
    /// splits a message or tool call, so the pages are joined as they are.
    pub fn prepend(&mut self, older: &[TranscriptEntry]) {
        let mut entries = older.to_vec();
        entries.append(&mut self.entries);
        *self = Transcript::from_entries(entries);
    }

    fn reindex(&mut self) {
        self.index.clear();
        for (i, e) in self.entries.iter().enumerate() {
            if let Some(k) = key(&e.update) {
                self.index.insert(k, i);
            }
        }
    }

    fn push(&mut self, key: Option<Key>, at: Timestamp, update: SessionUpdate) {
        if let Some(k) = key {
            self.index.insert(k, self.entries.len());
        }
        self.entries.push(TranscriptEntry { at, update });
    }

    /// Appends text chunks to the entry with the same message id; anything
    /// else (no id, non-text content) becomes its own entry.
    fn chunk(&mut self, at: Timestamp, update: &SessionUpdate, key: Option<Key>) {
        let Some(key) = key else {
            return self.push(None, at, update.clone());
        };
        let Some(&i) = self.index.get(&key) else {
            return self.push(Some(key), at, update.clone());
        };
        let (Some(new), Some(old)) = (chunk_text(update), chunk_mut(&mut self.entries[i].update))
        else {
            return self.push(None, at, update.clone());
        };
        match old {
            ContentBlock::Text(t) => t.text.push_str(&new),
            _ => self.push(None, at, update.clone()),
        }
    }
}

fn key(u: &SessionUpdate) -> Option<Key> {
    Some(match u {
        SessionUpdate::UserMessageChunk(c) => Key::User(c.message_id.as_ref()?.to_string()),
        SessionUpdate::AgentMessageChunk(c) => Key::Agent(c.message_id.as_ref()?.to_string()),
        SessionUpdate::AgentThoughtChunk(c) => Key::Thought(c.message_id.as_ref()?.to_string()),
        SessionUpdate::ToolCall(t) => Key::Tool(t.tool_call_id.to_string()),
        SessionUpdate::CompactionUpdate(c) => Key::Compaction(c.compaction_id.to_string()),
        _ => return None,
    })
}

fn chunk_text(u: &SessionUpdate) -> Option<String> {
    match u {
        SessionUpdate::UserMessageChunk(c)
        | SessionUpdate::AgentMessageChunk(c)
        | SessionUpdate::AgentThoughtChunk(c) => match &c.content {
            ContentBlock::Text(t) => Some(t.text.clone()),
            _ => None,
        },
        _ => None,
    }
}

fn chunk_mut(u: &mut SessionUpdate) -> Option<&mut ContentBlock> {
    match u {
        SessionUpdate::UserMessageChunk(c)
        | SessionUpdate::AgentMessageChunk(c)
        | SessionUpdate::AgentThoughtChunk(c) => Some(&mut c.content),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::{
        CompactionStatus, CompactionUpdate, ContentChunk, MessageId, TextContent, ToolCallStatus,
        ToolCallUpdate, ToolCallUpdateFields,
    };

    fn chunk(id: &str, text: &str) -> SessionUpdate {
        SessionUpdate::AgentMessageChunk(
            ContentChunk::new(ContentBlock::Text(TextContent::new(text)))
                .message_id(MessageId::new(id)),
        )
    }

    fn text(e: &TranscriptEntry) -> &str {
        match &e.update {
            SessionUpdate::AgentMessageChunk(c) => match &c.content {
                ContentBlock::Text(t) => &t.text,
                _ => panic!(),
            },
            _ => panic!(),
        }
    }

    #[test]
    fn merges_chunks_tools_and_compactions() {
        let mut t = Transcript::default();
        t.apply(Timestamp(1), &chunk("m1", "Hel"));
        t.apply(Timestamp(2), &chunk("m1", "lo"));
        t.apply(
            Timestamp(3),
            &SessionUpdate::ToolCall(ToolCall::new("t1", "bash ls")),
        );
        t.apply(Timestamp(4), &chunk("m2", "next"));
        t.apply(
            Timestamp(5),
            &SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(
                "t1",
                ToolCallUpdateFields::new().status(ToolCallStatus::Completed),
            )),
        );
        t.apply(
            Timestamp(6),
            &SessionUpdate::CompactionUpdate(CompactionUpdate::new(
                "c1",
                CompactionStatus::InProgress,
            )),
        );
        t.apply(
            Timestamp(7),
            &SessionUpdate::CompactionUpdate(CompactionUpdate::new(
                "c1",
                CompactionStatus::Completed,
            )),
        );
        let e = t.entries();
        assert_eq!(e.len(), 4);
        assert_eq!((text(&e[0]), e[0].at), ("Hello", Timestamp(1)));
        let SessionUpdate::ToolCall(call) = &e[1].update else {
            panic!()
        };
        assert_eq!(
            (call.title.as_str(), call.status),
            ("bash ls", ToolCallStatus::Completed)
        );
        assert_eq!(text(&e[2]), "next");
        let SessionUpdate::CompactionUpdate(c) = &e[3].update else {
            panic!()
        };
        assert_eq!(c.status, CompactionStatus::Completed);
    }

    /// A page can repeat a key (a session shown again after a "new session"
    /// marker): it installs as is, and later chunks merge into the last copy.
    #[test]
    fn pages_with_repeated_keys_install_and_prepend_unchanged() {
        let page = |texts: &[(&str, &str)]| {
            texts
                .iter()
                .map(|(id, text)| TranscriptEntry {
                    at: Timestamp(1),
                    update: chunk(id, text),
                })
                .collect::<Vec<_>>()
        };
        let mut t = Transcript::from_entries(page(&[("m1", "first"), ("m2", "x")]));
        t.prepend(&page(&[("m1", "older"), ("m2", "reply")]));
        t.apply(Timestamp(2), &chunk("m1", "+"));
        t.apply(
            Timestamp(3),
            &SessionUpdate::ToolCall(ToolCall::new("t1", "bash ls")),
        );
        let texts: Vec<_> = t.entries().iter().take(4).map(text).collect();
        assert_eq!(texts, ["older", "reply", "first+", "x"]);
        assert_eq!(t.entries().len(), 5);
    }

    #[test]
    fn orphan_tool_updates_and_idless_chunks_get_their_own_entries() {
        let mut t = Transcript::default();
        t.apply(
            Timestamp(1),
            &SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(
                "x",
                ToolCallUpdateFields::new().status(ToolCallStatus::Failed),
            )),
        );
        let plain = SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::Text(
            TextContent::new("a"),
        )));
        t.apply(Timestamp(2), &plain);
        t.apply(Timestamp(3), &plain);
        assert_eq!(t.entries().len(), 3);
    }
}
