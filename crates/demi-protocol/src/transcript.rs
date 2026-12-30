//! Coalesces live updates into transcript entries: streamed
//! chunks merge by message id, tool calls absorb their updates, compactions
//! keep their latest state. The renderer draws only the entries.

use std::collections::HashMap;

use crate::acp::{
    ContentBlock, SessionUpdate, ToolCall, ToolCallContent, ToolCallStatus, ToolCallUpdate,
};
use crate::event::TranscriptEntry;
use crate::ids::Timestamp;
use crate::meta::{CodemodeRole, DemiMeta, ProjectResultProvenance};

/// A wait is a child source only when the adapter annotated its intact
/// successful direct return. Keep the witnessed shape (one nonblank text
/// block) at the consumers too; a mixed or partial row stays tool activity.
pub fn verified_wait_project(tool: &ToolCall) -> Option<ProjectResultProvenance> {
    let [ToolCallContent::Content(part)] = tool.content.as_slice() else {
        return None;
    };
    if tool.name.as_deref() != Some("wait")
        || tool.status != ToolCallStatus::Completed
        || tool.tool_call_id.to_string().trim().is_empty()
        || !matches!(&part.content, ContentBlock::Text(t) if !t.text.trim().is_empty())
    {
        return None;
    }
    DemiMeta::read(tool.meta.as_ref()).project_result
}

/// Coalescing identity, not proof of a unique row or of receipt eligibility.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Key {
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

/// Nested starts create their own rows. Reusing an ID patches an earlier
/// position, so it cannot establish continuity. A model-issued parent, on
/// the other hand, can have a pending row from the argument stream.
fn patch_tool(tool: &mut ToolCall, update: &ToolCallUpdate, new_row: bool) {
    if update.fields.status == Some(ToolCallStatus::InProgress) {
        let codemode = DemiMeta::read(update.meta.as_ref())
            .codemode
            .filter(|role| {
                new_row
                    || matches!(role, CodemodeRole::Parent(_))
                        && tool.status == ToolCallStatus::Pending
            });
        let mut meta = DemiMeta::read(tool.meta.as_ref());
        if meta.codemode != codemode {
            meta.codemode = codemode;
            meta.write(&mut tool.meta);
        }
    }
    tool.update(update.fields.clone());
}

impl Transcript {
    pub fn entries(&self) -> &[TranscriptEntry] {
        &self.entries
    }

    /// Applies one live update and reports the position it touched, if any.
    /// An in-place tool patch may report a position even if its fields were equal.
    pub fn apply(&mut self, at: Timestamp, update: &SessionUpdate) -> Option<usize> {
        let key = key(update);
        let existing = key.as_ref().and_then(|k| self.index.get(k)).copied();
        match update {
            SessionUpdate::UserMessageChunk(_)
            | SessionUpdate::AgentMessageChunk(_)
            | SessionUpdate::AgentThoughtChunk(_) => self.chunk(at, update, key, existing),
            SessionUpdate::ToolCall(_) | SessionUpdate::CompactionUpdate(_) => match existing {
                Some(i) if &self.entries[i].update == update => None,
                Some(i) => {
                    self.entries[i].update = update.clone();
                    Some(i)
                }
                None => Some(self.push(key, at, update.clone())),
            },
            SessionUpdate::ToolCallUpdate(u) => {
                match existing {
                    Some(i) => {
                        let SessionUpdate::ToolCall(t) = &mut self.entries[i].update else {
                            return None;
                        };
                        if u.fields == Default::default() {
                            return None;
                        }
                        patch_tool(t, u, false);
                        // A witness belongs to this return, not to every
                        // subsequent output on the same tool call ID.
                        // A sliced/orphan update cannot supply it either.
                        if t.name.as_deref() == Some("wait")
                            && (u.fields.status.is_some() || u.fields.content.is_some())
                        {
                            let mut meta = DemiMeta::read(t.meta.as_ref());
                            let project = (u.fields.status == Some(ToolCallStatus::Completed)
                                && u.fields.content.is_some())
                            .then(|| DemiMeta::read(u.meta.as_ref()).project_result)
                            .flatten();
                            if project != meta.project_result {
                                meta.project_result = project;
                                meta.write(&mut t.meta);
                            }
                        }
                        Some(i)
                    }
                    // An update for a call we never saw starts one.
                    None => {
                        let mut t = ToolCall::new(u.tool_call_id.clone(), "");
                        patch_tool(&mut t, u, true);
                        Some(self.push(key, at, SessionUpdate::ToolCall(t)))
                    }
                }
            }
            SessionUpdate::Plan(_) | SessionUpdate::Notice(_) => {
                Some(self.push(None, at, update.clone()))
            }
            _ => None,
        }
    }

    /// Installs entries already coalesced (a `transcript.get` page) as they
    /// are, never re-coalescing them. If a key repeats, later updates merge
    /// into its last occurrence.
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
    pub fn prepend(&mut self, mut older: Vec<TranscriptEntry>) {
        if !older.is_empty() {
            older.append(&mut self.entries);
            *self = Transcript::from_entries(older);
        }
    }

    fn reindex(&mut self) {
        self.index.clear();
        for (i, e) in self.entries.iter().enumerate() {
            if let Some(k) = key(&e.update) {
                self.index.insert(k, i);
            }
        }
    }

    fn push(&mut self, key: Option<Key>, at: Timestamp, update: SessionUpdate) -> usize {
        let i = self.entries.len();
        if let Some(k) = key {
            self.index.insert(k, i);
        }
        self.entries.push(TranscriptEntry { at, update });
        i
    }

    /// Appends text chunks to the entry with the same message id; anything
    /// else (no id, non-text content) becomes its own entry.
    fn chunk(
        &mut self,
        at: Timestamp,
        update: &SessionUpdate,
        key: Option<Key>,
        existing: Option<usize>,
    ) -> Option<usize> {
        // A settled reply can be attributed only after its text has already
        // streamed. Its zero-text metadata patch must never create a row.
        if let SessionUpdate::AgentMessageChunk(patch) = update
            && matches!(&patch.content, ContentBlock::Text(text) if text.text.is_empty())
            && let Some(context) = DemiMeta::read(patch.meta.as_ref()).project_reply_to
        {
            if let Some(i) = existing
                && let SessionUpdate::AgentMessageChunk(chunk) = &mut self.entries[i].update
                && matches!(&chunk.content, ContentBlock::Text(text) if !text.text.is_empty())
            {
                let mut meta = DemiMeta::read(chunk.meta.as_ref());
                if meta.project_reply_to.is_none() {
                    meta.project_reply_to = Some(context);
                    meta.write(&mut chunk.meta);
                    return Some(i);
                }
            }
            return None;
        }
        let Some(i) = existing else {
            return Some(self.push(key, at, update.clone()));
        };
        let (Some(new), Some(old)) = (chunk_text(update), chunk_mut(&mut self.entries[i].update))
        else {
            return Some(self.push(None, at, update.clone()));
        };
        match old {
            ContentBlock::Text(_) if new.is_empty() => None,
            ContentBlock::Text(t) => {
                t.text.push_str(new);
                Some(i)
            }
            _ => Some(self.push(None, at, update.clone())),
        }
    }
}

/// The key used by the transcript reducer; hydrated pages may repeat it.
pub fn key(u: &SessionUpdate) -> Option<Key> {
    Some(match u {
        SessionUpdate::UserMessageChunk(c) => Key::User(c.message_id.as_ref()?.to_string()),
        SessionUpdate::AgentMessageChunk(c) => Key::Agent(c.message_id.as_ref()?.to_string()),
        SessionUpdate::AgentThoughtChunk(c) => Key::Thought(c.message_id.as_ref()?.to_string()),
        SessionUpdate::ToolCall(t) => Key::Tool(t.tool_call_id.to_string()),
        SessionUpdate::ToolCallUpdate(u) => Key::Tool(u.tool_call_id.to_string()),
        SessionUpdate::CompactionUpdate(c) => Key::Compaction(c.compaction_id.to_string()),
        _ => return None,
    })
}

fn chunk_text(u: &SessionUpdate) -> Option<&str> {
    match u {
        SessionUpdate::UserMessageChunk(c)
        | SessionUpdate::AgentMessageChunk(c)
        | SessionUpdate::AgentThoughtChunk(c) => match &c.content {
            ContentBlock::Text(t) => Some(&t.text),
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
        CompactionStatus, CompactionUpdate, Content, ContentChunk, MessageId, TextContent,
        ToolCallUpdate, ToolCallUpdateFields,
    };
    use crate::meta::{Origin, ProjectReplyContext, ProjectResultProvenance};

    fn lane() -> ProjectResultProvenance {
        ProjectResultProvenance {
            root_id: "root".into(),
            lead_id: "lead".into(),
        }
    }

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
    fn a_reused_tool_id_cannot_retrofit_a_codemode_branch() {
        use crate::meta::{CodemodeCall, CodemodeRole};
        let role = CodemodeRole::Child(CodemodeCall {
            launch: 1,
            execution: 1,
        });
        let mut meta = None;
        DemiMeta {
            codemode: Some(role),
            ..Default::default()
        }
        .write(&mut meta);
        let child = SessionUpdate::ToolCallUpdate(
            ToolCallUpdate::new(
                "x",
                ToolCallUpdateFields::new().status(ToolCallStatus::InProgress),
            )
            .meta(meta),
        );
        let mut transcript = Transcript::default();
        transcript.apply(Timestamp(1), &child);
        transcript.apply(
            Timestamp(2),
            &SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(
                "x",
                ToolCallUpdateFields::new().status(ToolCallStatus::Completed),
            )),
        );
        transcript.apply(Timestamp(3), &chunk("interruption", "unrelated"));
        // The reducer patches the old position. A new start cannot claim
        // continuity through the intervening message.
        assert_eq!(transcript.apply(Timestamp(4), &child), Some(0));
        let SessionUpdate::ToolCall(t) = &transcript.entries()[0].update else {
            panic!()
        };
        assert!(DemiMeta::read(t.meta.as_ref()).codemode.is_none());
    }

    #[test]
    fn settled_reply_patches_only_exact_existing_nonempty_assistant_rows() {
        let context = ProjectReplyContext {
            project: lane(),
            source_id: "opening".to_owned(),
        };
        let patch_meta = DemiMeta {
            project_reply_to: Some(context.clone()),
            ..Default::default()
        };
        let patch = |id: &str| {
            let SessionUpdate::AgentMessageChunk(mut c) = chunk(id, "") else {
                unreachable!()
            };
            patch_meta.write(&mut c.meta);
            SessionUpdate::AgentMessageChunk(c)
        };
        let SessionUpdate::AgentMessageChunk(mut existing) = chunk("actual", "Reply text") else {
            unreachable!()
        };
        let original_meta = DemiMeta {
            origin: Some(Origin::Director),
            ..Default::default()
        };
        original_meta.write(&mut existing.meta);
        existing
            .meta
            .as_mut()
            .unwrap()
            .insert("other-key".to_owned(), serde_json::json!(42));

        let mut t = Transcript::default();
        assert_eq!(t.apply(Timestamp(1), &patch("sliced")), None);
        assert!(t.entries().is_empty());
        t.apply(Timestamp(2), &chunk("first", "Unrelated reply"));
        t.apply(Timestamp(3), &chunk("empty", ""));
        t.apply(Timestamp(4), &SessionUpdate::AgentMessageChunk(existing));
        let prior = t.entries().to_vec();
        assert_eq!(t.apply(Timestamp(5), &patch("empty")), None);
        assert_eq!(t.apply(Timestamp(6), &patch("unknown")), None);
        assert_eq!(t.apply(Timestamp(7), &patch("actual")), Some(2));
        assert_eq!(t.apply(Timestamp(8), &patch("actual")), None);
        assert_eq!(t.apply(Timestamp(9), &chunk("actual", "")), None);
        assert_eq!(&t.entries()[..2], &prior[..2]);
        assert_eq!(t.entries().len(), 3);
        assert_eq!(t.entries()[2].at, Timestamp(4));
        assert_eq!(text(&t.entries()[2]), "Reply text");
        let SessionUpdate::AgentMessageChunk(c) = &t.entries()[2].update else {
            unreachable!()
        };
        let meta = DemiMeta::read(c.meta.as_ref());
        assert_eq!(meta.project_reply_to, Some(context));
        assert_eq!(meta.origin, original_meta.origin);
        assert_eq!(c.meta.as_ref().unwrap()["other-key"], 42);
    }

    #[test]
    fn completed_project_tool_metadata_belongs_only_to_the_witnessed_return() {
        let mut meta = None;
        DemiMeta {
            project_result: Some(lane()),
            ..Default::default()
        }
        .write(&mut meta);
        let mut t = Transcript::default();
        t.apply(
            Timestamp(1),
            &SessionUpdate::ToolCall(ToolCall::new("actual", "wait").name("wait")),
        );
        let output = |text: &str| {
            vec![ToolCallContent::Content(Content::new(ContentBlock::Text(
                TextContent::new(text),
            )))]
        };
        for (id, status) in [
            ("sliced", ToolCallStatus::Completed),
            ("actual", ToolCallStatus::Failed),
        ] {
            t.apply(
                Timestamp(2),
                &SessionUpdate::ToolCallUpdate(
                    ToolCallUpdate::new(
                        id,
                        ToolCallUpdateFields::new()
                            .status(status)
                            .content(output("return")),
                    )
                    .meta(meta.clone()),
                ),
            );
        }
        let provenance = |entry: &TranscriptEntry| {
            let SessionUpdate::ToolCall(tool) = &entry.update else {
                unreachable!()
            };
            verified_wait_project(tool)
        };
        assert!(t.entries().iter().all(|e| provenance(e).is_none()));
        t.apply(
            Timestamp(3),
            &SessionUpdate::ToolCallUpdate(
                ToolCallUpdate::new(
                    "actual",
                    ToolCallUpdateFields::new()
                        .status(ToolCallStatus::Completed)
                        .content(output("Verified return")),
                )
                .meta(meta),
            ),
        );
        assert_eq!(provenance(&t.entries()[0]), Some(lane()));
        assert_eq!(provenance(&t.entries()[1]), None);
        t.apply(
            Timestamp(4),
            &SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(
                "actual",
                ToolCallUpdateFields::new().content(output("Unwitnessed replacement")),
            )),
        );
        assert_eq!(provenance(&t.entries()[0]), None);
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

    /// A page that repeats a key installs as is, and later chunks merge into
    /// the last copy.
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
        t.prepend(page(&[("m1", "older"), ("m2", "reply")]));
        assert_eq!(t.apply(Timestamp(2), &chunk("m1", "+")), Some(2));
        t.apply(
            Timestamp(3),
            &SessionUpdate::ToolCall(ToolCall::new("t1", "bash ls")),
        );
        let texts: Vec<_> = t.entries().iter().take(4).map(text).collect();
        assert_eq!(texts, ["older", "reply", "first+", "x"]);
        assert_eq!(t.entries().len(), 5);
    }

    #[test]
    fn live_and_paged_keys_match_without_cross_kind_collisions() {
        use serde_json::json;

        // All five namespaces deliberately share one id. Both fresh live
        // lookup and reindexing a page must resolve the same distinct keys.
        let initial: Vec<SessionUpdate> = serde_json::from_value(json!([
            {"sessionUpdate": "user_message_chunk", "messageId": "same",
             "content": {"type": "text", "text": "user"}},
            {"sessionUpdate": "agent_message_chunk", "messageId": "same",
             "content": {"type": "text", "text": "agent"}},
            {"sessionUpdate": "agent_thought_chunk", "messageId": "same",
             "content": {"type": "text", "text": "thought"}},
            {"sessionUpdate": "tool_call", "toolCallId": "same", "title": "run"},
            {"sessionUpdate": "compaction_update", "compactionId": "same", "status": "in_progress"}
        ]))
        .unwrap();
        let updates: Vec<SessionUpdate> = serde_json::from_value(json!([
            {"sessionUpdate": "user_message_chunk", "messageId": "same",
             "content": {"type": "text", "text": "+"}},
            {"sessionUpdate": "agent_message_chunk", "messageId": "same",
             "content": {"type": "text", "text": "+"}},
            {"sessionUpdate": "agent_thought_chunk", "messageId": "same",
             "content": {"type": "text", "text": "+"}},
            {"sessionUpdate": "tool_call_update", "toolCallId": "same", "status": "completed"},
            {"sessionUpdate": "compaction_update", "compactionId": "same", "status": "completed"}
        ]))
        .unwrap();
        let page: Vec<_> = initial
            .iter()
            .map(|update| TranscriptEntry {
                at: Timestamp(1),
                update: update.clone(),
            })
            .collect();
        let mut live = Transcript::default();
        for (i, update) in initial.iter().enumerate() {
            assert_eq!(live.apply(Timestamp(1), update), Some(i));
        }
        let mut paged = Transcript::from_entries(page.clone());
        // A repeated earlier page stays unchanged; only its last occurrence
        // is eligible for later chunks, tool patches and compactions.
        let mut prepended = Transcript::from_entries(page.clone());
        prepended.prepend(page.clone());
        for (t, offset) in [(&mut live, 0), (&mut paged, 0), (&mut prepended, 5)] {
            for (i, update) in updates.iter().enumerate() {
                assert_eq!(t.apply(Timestamp(2), update), Some(i + offset));
            }
        }
        assert_eq!(live.entries(), paged.entries());
        assert_eq!(live.entries().len(), 5);
        assert_eq!(&prepended.entries()[..5], &page);
        assert_eq!(&prepended.entries()[5..], live.entries());
        for (entry, expected) in live
            .entries()
            .iter()
            .take(3)
            .zip(["user+", "agent+", "thought+"])
        {
            assert_eq!(chunk_text(&entry.update), Some(expected));
            assert_eq!(entry.at, Timestamp(1));
        }
        let SessionUpdate::ToolCall(tool) = &live.entries()[3].update else {
            panic!()
        };
        assert_eq!(tool.status, ToolCallStatus::Completed);
        let SessionUpdate::CompactionUpdate(compaction) = &live.entries()[4].update else {
            panic!()
        };
        assert_eq!(compaction.status, CompactionStatus::Completed);

        // A later full call replaces the patched call under that same key.
        live.apply(
            Timestamp(3),
            &SessionUpdate::ToolCall(ToolCall::new("same", "replacement")),
        );
        assert_eq!(live.entries().len(), 5);
        let SessionUpdate::ToolCall(tool) = &live.entries()[3].update else {
            panic!()
        };
        assert_eq!(tool.title, "replacement");
        assert_eq!(live.entries()[3].at, Timestamp(1));
    }

    #[test]
    fn nontext_and_idless_chunks_stay_separate_and_ignored_updates_stay_out() {
        use serde_json::json;
        let mut t = Transcript::default();
        let image: SessionUpdate = serde_json::from_value(json!({
            "sessionUpdate": "agent_message_chunk", "messageId": "m1",
            "content": {"type": "image", "data": "AA==", "mimeType": "image/png"}
        }))
        .unwrap();
        t.apply(Timestamp(1), &chunk("m1", "first"));
        t.apply(Timestamp(2), &image);
        t.apply(Timestamp(3), &chunk("m1", "+"));
        t.apply(Timestamp(4), &image);
        let idless: SessionUpdate = serde_json::from_value(json!({
            "sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "plain"}
        }))
        .unwrap();
        t.apply(Timestamp(5), &idless);
        t.apply(Timestamp(6), &idless);
        let ignored: SessionUpdate = serde_json::from_value(json!({
            "sessionUpdate": "available_commands_update", "availableCommands": []
        }))
        .unwrap();
        t.apply(Timestamp(7), &ignored);
        assert_eq!(t.entries().len(), 5);
        assert_eq!(text(&t.entries()[0]), "first+");
        assert_eq!(t.entries()[1].update, image);
        assert_eq!(t.entries()[2].update, image);
        assert_eq!(t.entries()[3].update, idless);
        assert_eq!(t.entries()[4].update, idless);

        // If the first indexed entry is nontext, a later text chunk must
        // not overwrite it either.
        let mut first_image = Transcript::default();
        first_image.apply(Timestamp(1), &image);
        first_image.apply(Timestamp(2), &chunk("m1", "text"));
        assert_eq!(first_image.entries().len(), 2);
        assert_eq!(first_image.entries()[0].update, image);
        assert_eq!(text(&first_image.entries()[1]), "text");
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
        // Repeated orphan patches find the synthesized full call, including
        // after a page reindex, rather than creating duplicate tool rows.
        t = Transcript::from_entries(t.entries().to_vec());
        t.apply(
            Timestamp(2),
            &SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(
                "x",
                ToolCallUpdateFields::new().title("patched"),
            )),
        );
        let SessionUpdate::ToolCall(tool) = &t.entries()[0].update else {
            panic!()
        };
        assert_eq!(
            (tool.title.as_str(), tool.status),
            ("patched", ToolCallStatus::Failed)
        );
        let plain = SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::Text(
            TextContent::new("a"),
        )));
        t.apply(Timestamp(2), &plain);
        t.apply(Timestamp(3), &plain);
        assert_eq!(t.entries().len(), 3);
    }
}
