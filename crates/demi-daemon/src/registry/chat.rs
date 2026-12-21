//! Durable owner Quiet Chat presentation, exact transcript-key receipts and
//! bounded lead settlement lookup. Folds are local to a chat. Only an exact
//! lead link can change owner attention; no read choice claims a delivery.

use std::collections::HashSet;

use demi_protocol::chat::{
    ChatBlockKey, ChatBlockKind, ChatBlockState, ChatLeadLink, ChatLeadState, ChatState,
    ChatStateParams, ChatStateV2, ChatTopicLink, MAX_CHAT_KEYS, MAX_CHAT_RECENT_LEAD_REPLIES,
    SetChatBlockSeenParams, SetChatPresentationParams,
};
use demi_protocol::delivery::TurnStatus;
use demi_protocol::ids::{AgentId, DeliveryId};
use demi_protocol::project::LeadReplyHistoryItem;
use rusqlite::{Connection, OptionalExtension, params};

use super::lead_replies::{bounded_replies, exact_reply_with_report, mark_seen, receipt_in_lane};
use super::result_sources::live_root;
use super::{ChatWriteError, Registry};
use crate::util::Result;

pub(super) const DDL: &str = "
CREATE TABLE IF NOT EXISTS chat_presentations(
  agent_id TEXT PRIMARY KEY, all_activity INTEGER NOT NULL CHECK(all_activity IN (0, 1)));
CREATE TABLE IF NOT EXISTS chat_blocks(
  agent_id TEXT NOT NULL, kind TEXT NOT NULL,
  block_id TEXT NOT NULL, seen INTEGER NOT NULL CHECK(seen IN (0, 1)),
  PRIMARY KEY(agent_id, kind, block_id),
  CHECK(kind IN ('assistant', 'user', 'child_tool', 'settlement')));
";

fn require_agent(c: &Connection, id: &AgentId) -> rusqlite::Result<bool> {
    c.query_row(
        "SELECT EXISTS(SELECT 1 FROM agents WHERE id = ?1)",
        [&id.0],
        |r| r.get(0),
    )
}

fn kind_text(kind: ChatBlockKind) -> &'static str {
    match kind {
        ChatBlockKind::Assistant => "assistant",
        ChatBlockKind::User => "user",
        ChatBlockKind::ChildTool => "child_tool",
        ChatBlockKind::Settlement => "settlement",
    }
}

fn block_state(
    c: &Connection,
    agent: &AgentId,
    key: &ChatBlockKey,
) -> rusqlite::Result<Option<bool>> {
    c.query_row(
        "SELECT seen FROM chat_blocks WHERE agent_id = ?1 AND kind = ?2 AND block_id = ?3",
        params![agent.0, kind_text(key.kind), key.id],
        |r| r.get(0),
    )
    .optional()
}

/// The durable fold lives in the lead's own chat, under an exact settlement
/// key. Its assistant alias is valid only if that source identifies one fact
/// in this chat, not merely one candidate in the current director's lane.
struct LeadBlock {
    settlement: ChatBlockKey,
    assistant: Option<ChatBlockKey>,
}

impl LeadBlock {
    fn id(&self) -> DeliveryId {
        DeliveryId(self.settlement.id.clone())
    }

    fn seen(&self, c: &Connection, lead: &AgentId) -> rusqlite::Result<Option<bool>> {
        let value = block_state(c, lead, &self.settlement)?;
        if value.is_none()
            && let Some(assistant) = &self.assistant
        {
            // A local assistant key can have been written before settlement.
            return block_state(c, lead, assistant);
        }
        Ok(value)
    }

    /// The caller has verified that `reply` belongs to this block in the
    /// current lane. Apply the same eligibility at projection and commit.
    fn passive_text<'a>(
        &self,
        reply: &'a LeadReplyHistoryItem,
        fold: Option<bool>,
    ) -> Option<&'a str> {
        let result = &reply.reply.result;
        (self.assistant.is_some()
            && !reply.seen
            && fold != Some(false)
            && result.status == TurnStatus::Done
            && result.error.is_none()
            && !result.truncated)
            .then_some(result.text.as_str())
    }
}

fn resolve_assistant(
    c: &Connection,
    lead: &AgentId,
    source: &str,
) -> rusqlite::Result<Option<DeliveryId>> {
    if !ChatBlockKey::valid_transcript_id(source) {
        return Ok(None);
    }
    let mut q = c.prepare(
        "SELECT id, source_root_id IS NOT NULL AND source_root_id=source_parent_id
         FROM turn_results WHERE worker_id=?1 AND source_message_id=?2 LIMIT 2",
    )?;
    let mut rows = q.query(params![lead.0, source])?;
    let Some(first) = rows.next()? else {
        return Ok(None);
    };
    let id = DeliveryId(first.get(0)?);
    let direct: bool = first.get(1)?;
    Ok((direct && rows.next()?.is_none()).then_some(id))
}

fn settlement_key(id: DeliveryId) -> ChatBlockKey {
    ChatBlockKey {
        kind: ChatBlockKind::Settlement,
        id: id.0,
    }
}

fn resolve_lead_block(
    c: &Connection,
    lead: &AgentId,
    key: &ChatBlockKey,
) -> rusqlite::Result<Option<LeadBlock>> {
    match key.kind {
        ChatBlockKind::Assistant => Ok(resolve_assistant(c, lead, &key.id)?.map(|id| LeadBlock {
            settlement: settlement_key(id),
            assistant: Some(key.clone()),
        })),
        ChatBlockKind::Settlement => {
            let source: Option<Option<String>> = c
                .query_row(
                    "SELECT source_message_id FROM turn_results
                 WHERE id=?1 AND source_root_id=source_parent_id AND worker_id=?2",
                    params![key.id, lead.0],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(source) = source else {
                return Ok(None);
            };
            let assistant = if let Some(id) = source
                && resolve_assistant(c, lead, &id)?.is_some_and(|same| same.0 == key.id)
            {
                Some(ChatBlockKey {
                    kind: ChatBlockKind::Assistant,
                    id,
                })
            } else {
                None
            };
            Ok(Some(LeadBlock {
                settlement: key.clone(),
                assistant,
            }))
        }
        ChatBlockKind::User | ChatBlockKind::ChildTool => Ok(None),
    }
}

impl Registry {
    /// Read durable preference and exact key receipts, plus the selected
    /// lead's exact matches and newest bounded fallback page.
    pub(crate) fn chat_state(&self, p: &ChatStateParams) -> Result<ChatState> {
        let state = self.chat_state_v2(p)?;
        Ok(ChatState {
            all_activity: state.all_activity,
            blocks: state.blocks,
            lead: state.lead,
            topic_links: state
                .topic_links
                .into_iter()
                .filter_map(|row| {
                    Some(ChatTopicLink {
                        key: row.key,
                        link: row.link.into_project()?,
                        title: row.title,
                    })
                })
                .collect(),
        })
    }

    pub(crate) fn chat_state_v2(&self, p: &ChatStateParams) -> Result<ChatStateV2> {
        if p.keys.len() > MAX_CHAT_KEYS {
            return Err(format!(
                "at most {MAX_CHAT_KEYS} chat keys may be requested"
            ));
        }
        for key in &p.keys {
            key.validate()?;
        }
        self.with_tx(|tx| {
            if !require_agent(tx, &p.id)? {
                return Err(format!("unknown agent {}", p.id).into());
            }
            let all_activity = tx
                .query_row(
                    "SELECT all_activity FROM chat_presentations WHERE agent_id = ?1",
                    [&p.id.0],
                    |r| r.get(0),
                )
                .optional()?
                .unwrap_or(false);
            let root = live_root(tx, &p.id)?;
            let mut requested = HashSet::new();
            let mut blocks = Vec::new();
            let mut topic_links = Vec::new();
            for key in &p.keys {
                if !requested.insert(key) {
                    continue;
                }
                let (seen, link) = if let Some(block) = resolve_lead_block(tx, &p.id, key)? {
                    let fold = block.seen(tx, &p.id)?;
                    let link = if let Some(root) = &root {
                        exact_reply_with_report(tx, root, &p.id, &block.id())?.map(
                            |(reply, report_outcome)| ChatLeadLink {
                                passive_text: if key.kind == ChatBlockKind::Assistant {
                                    block.passive_text(&reply, fold).map(str::to_owned)
                                } else {
                                    None
                                },
                                id: reply.reply.id,
                                turn: reply.reply.result.turn,
                                report_outcome,
                            },
                        )
                    } else {
                        None
                    };
                    (fold, link)
                } else {
                    (block_state(tx, &p.id, key)?, None)
                };
                if let Some(topic) = super::topics::chat_topic_link(tx, &p.id, key)? {
                    topic_links.push(topic);
                }
                blocks.push(ChatBlockState {
                    key: key.clone(),
                    seen,
                    link,
                });
            }
            let lead = if let Some(root_id) = root {
                Some(ChatLeadState {
                    through_turn: super::turn_results::settled_through(tx, &p.id)?,
                    recent: bounded_replies(
                        tx,
                        &root_id,
                        &p.id,
                        i64::MAX, // Recorded turns are u32: the newest page has no cursor.
                        MAX_CHAT_RECENT_LEAD_REPLIES,
                    )?,
                    root_id,
                })
            } else {
                None
            };
            Ok(ChatStateV2 {
                all_activity,
                blocks,
                topic_links,
                lead,
            })
        })
    }

    /// Persist only the non-default All preference; Quiet is the absence of
    /// a row. Returns true only when the effective preference changed.
    pub(crate) fn set_chat_presentation(
        &self,
        p: &SetChatPresentationParams,
    ) -> std::result::Result<bool, ChatWriteError> {
        self.transaction(|tx| {
            if !require_agent(tx, &p.id)? {
                return Err(ChatWriteError::Refused(format!("unknown agent {}", p.id)));
            }
            let old = tx
                .query_row(
                    "SELECT all_activity FROM chat_presentations WHERE agent_id = ?1",
                    [&p.id.0],
                    |r| r.get::<_, bool>(0),
                )
                .optional()?
                .unwrap_or(false);
            if old == p.all_activity {
                return Ok(false);
            }
            if p.all_activity {
                tx.execute(
                    "INSERT INTO chat_presentations(agent_id, all_activity) VALUES (?1, 1)
                     ON CONFLICT(agent_id) DO UPDATE SET all_activity = 1",
                    [&p.id.0],
                )?;
            } else {
                tx.execute(
                    "DELETE FROM chat_presentations WHERE agent_id = ?1",
                    [&p.id.0],
                )?;
            }
            Ok(true)
        })
    }

    /// Set exact durable fold state and its expected lead receipt atomically.
    /// An absent receipt is an expectation too, not permission to adopt one
    /// that appeared since the owner read the block.
    pub(crate) fn set_chat_block_seen(
        &self,
        p: &SetChatBlockSeenParams,
    ) -> std::result::Result<bool, ChatWriteError> {
        p.key.validate().map_err(ChatWriteError::Refused)?;
        if let Some(receipt) = &p.lead_receipt
            && receipt.0.len() > demi_protocol::chat::MAX_CHAT_KEY_ID_BYTES
        {
            return Err(ChatWriteError::Refused(format!(
                "lead receipt ID exceeds {} UTF-8 bytes",
                demi_protocol::chat::MAX_CHAT_KEY_ID_BYTES
            )));
        }
        self.transaction(|tx| {
            if !require_agent(tx, &p.id)? {
                return Err(ChatWriteError::Refused(format!("unknown agent {}", p.id)));
            }
            let root = live_root(tx, &p.id)?;
            let block = resolve_lead_block(tx, &p.id, &p.key)?;
            let receipt = if let (Some(root), Some(block)) = (&root, &block) {
                let id = block.id();
                receipt_in_lane(tx, root, &p.id, &id)?.then_some(id)
            } else {
                None
            };
            if p.lead_receipt != receipt {
                return Err(ChatWriteError::Refused(
                    "expected lead receipt does not match the current chat block".into(),
                ));
            }

            let key = block.as_ref().map_or(&p.key, |block| &block.settlement);
            let mut changed = tx.execute(
                "INSERT INTO chat_blocks(agent_id, kind, block_id, seen)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(agent_id, kind, block_id)
                 DO UPDATE SET seen = excluded.seen
                 WHERE chat_blocks.seen <> excluded.seen",
                params![p.id.0, kind_text(key.kind), key.id, p.seen],
            )? == 1;
            if let Some(assistant) = block.and_then(|block| block.assistant) {
                // An earlier write before source resolution is subsumed
                // by this canonical write; do not leave a stale alias.
                tx.execute(
                    "DELETE FROM chat_blocks WHERE agent_id=?1 AND kind='assistant' AND block_id=?2",
                    params![p.id.0, assistant.id],
                )?;
            }
            if let Some(id) = &receipt {
                changed |= mark_seen(tx, id, p.seen)?;
            }
            Ok(changed)
        })
    }
}

/// Re-resolve the assistant source at receipt time, not from a prior page.
/// The caller has already fetched this reply in the exact live lead lane.
pub(super) fn can_passively_read(
    c: &Connection,
    lead: &AgentId,
    reply: &LeadReplyHistoryItem,
) -> rusqlite::Result<bool> {
    let key = settlement_key(reply.reply.id.clone());
    let Some(block) = resolve_lead_block(c, lead, &key)? else {
        return Ok(false);
    };
    Ok(block.passive_text(reply, block.seen(c, lead)?).is_some())
}

#[cfg(test)]
mod tests;
