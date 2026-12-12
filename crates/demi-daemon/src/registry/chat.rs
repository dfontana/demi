//! Durable owner Quiet Chat presentation, exact transcript-key receipts and
//! bounded lead settlement lookup. These rows never participate in delivery
//! claims or the legacy unseen index except for the explicit-unread guard on
//! automatic `project.seeLeadReplies` receipts.

use std::collections::HashSet;

use demi_protocol::chat::{
    ChatBlockKey, ChatBlockKind, ChatLeadState, ChatState, ChatStateParams, MAX_CHAT_KEYS,
    MAX_CHAT_RECENT_LEAD_REPLIES, SetChatBlockSeenParams, SetChatPresentationParams,
};
use demi_protocol::ids::{AgentId, DeliveryId};
use rusqlite::{Connection, OptionalExtension, params};

use super::Registry;
use super::lead_replies::{bounded_replies, exact_reply, mark_seen, receipt_in_lane};
use super::result_sources::live_root;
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
        "SELECT r.id, s.result_id IS NOT NULL FROM turn_results r
         LEFT JOIN result_sources s ON s.result_id=r.id AND s.root_id=s.parent_id
         WHERE r.worker_id=?1 AND r.source_message_id=?2 LIMIT 2",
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
            let source: Option<Option<String>> = c.query_row(
                "SELECT r.source_message_id FROM result_sources s JOIN turn_results r ON r.id=s.result_id
                 WHERE s.result_id=?1 AND s.root_id=s.parent_id AND r.worker_id=?2",
                params![key.id, lead.0],
                |r| r.get(0),
            ).optional()?;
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
            let mut read = Vec::new();
            let mut unread = Vec::new();
            let mut requested = HashSet::new();
            let mut deliveries = HashSet::new();
            let mut replies = Vec::new();
            for key in &p.keys {
                if !requested.insert(key) {
                    continue;
                }
                let value = if let Some(block) = resolve_lead_block(tx, &p.id, key)? {
                    if let Some(root) = &root
                        && deliveries.insert(block.id())
                    {
                        replies.extend(exact_reply(tx, root, &p.id, &block.id())?);
                    }
                    block.seen(tx, &p.id)?
                } else {
                    block_state(tx, &p.id, key)?
                };
                match value {
                    Some(true) => read.push(key.clone()),
                    Some(false) => unread.push(key.clone()),
                    None => {}
                }
            }
            let lead = if let Some(root_id) = root {
                replies.sort_by_key(|item| std::cmp::Reverse(item.reply.result.turn));
                Some(ChatLeadState {
                    recent: bounded_replies(
                        tx,
                        &root_id,
                        &p.id,
                        i64::MAX, // Recorded turns are u32: the newest page has no cursor.
                        MAX_CHAT_RECENT_LEAD_REPLIES,
                    )?,
                    root_id,
                    replies,
                })
            } else {
                None
            };
            Ok(ChatState {
                all_activity,
                read,
                unread,
                lead,
            })
        })
    }

    /// Persist only the non-default All preference; Quiet is the absence of
    /// a row. Returns true only when the effective preference changed.
    pub(crate) fn set_chat_presentation(&self, p: &SetChatPresentationParams) -> Result<bool> {
        self.with_tx(|tx| {
            if !require_agent(tx, &p.id)? {
                return Err(format!("unknown agent {}", p.id).into());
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

    /// Set exact durable fold state and, when linked to a current lead result,
    /// its owner receipt atomically. Missing receipt IDs are inferred only
    /// from a unique assistant source ID or an exact settlement key.
    pub(crate) fn set_chat_block_seen(&self, p: &SetChatBlockSeenParams) -> Result<bool> {
        p.key.validate()?;
        if let Some(receipt) = &p.lead_receipt
            && receipt.0.len() > demi_protocol::chat::MAX_CHAT_KEY_ID_BYTES
        {
            return Err(format!(
                "lead receipt ID exceeds {} UTF-8 bytes",
                demi_protocol::chat::MAX_CHAT_KEY_ID_BYTES
            ));
        }
        self.with_tx(|tx| {
            if !require_agent(tx, &p.id)? {
                return Err(format!("unknown agent {}", p.id).into());
            }
            let root = live_root(tx, &p.id)?;
            let block = resolve_lead_block(tx, &p.id, &p.key)?;
            if let Some(explicit) = &p.lead_receipt {
                let Some(root) = root.as_ref() else {
                    return Err("lead receipt is unavailable in the selected agent's live lane".into());
                };
                if !receipt_in_lane(tx, root, &p.id, explicit)? {
                    return Err("lead receipt is unavailable in the selected agent's live lane".into());
                }
                if !block.as_ref().is_some_and(|block| block.settlement.id == explicit.0) {
                    return Err("lead receipt does not match the chat block key".into());
                }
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
            if let Some(block) = block {
                if let Some(assistant) = &block.assistant {
                    // An earlier write before source resolution is subsumed
                    // by this canonical write; do not leave a stale alias.
                    tx.execute(
                        "DELETE FROM chat_blocks WHERE agent_id=?1 AND kind='assistant' AND block_id=?2",
                        params![p.id.0, assistant.id],
                    )?;
                }
                if let Some(root) = &root
                    && receipt_in_lane(tx, root, &p.id, &block.id())?
                {
                    changed |= mark_seen(tx, &block.id(), p.seen)?;
                }
            }
            Ok(changed)
        })
    }
}

/// A delayed passive receipt cannot override an explicit unread choice.
/// The caller has already checked exact live lead membership.
pub(super) fn explicit_unread_receipt(
    c: &Connection,
    lead: &AgentId,
    delivery: &DeliveryId,
) -> rusqlite::Result<bool> {
    let key = settlement_key(delivery.clone());
    let Some(block) = resolve_lead_block(c, lead, &key)? else {
        return Ok(false);
    };
    Ok(block.seen(c, lead)? == Some(false))
}

#[cfg(test)]
mod tests;
