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
use super::lead_replies::{bounded_replies, exact_reply, live_root};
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

fn receipt_for_key(
    c: &Connection,
    root: &AgentId,
    lead: &AgentId,
    key: &ChatBlockKey,
) -> rusqlite::Result<Option<DeliveryId>> {
    match key.kind {
        ChatBlockKind::Assistant => unique_source_delivery(c, root, lead, &key.id),
        ChatBlockKind::Settlement => receipt_in_lane(c, root, lead, &key.id),
        ChatBlockKind::User | ChatBlockKind::ChildTool => Ok(None),
    }
}

fn receipt_in_lane(
    c: &Connection,
    root: &AgentId,
    lead: &AgentId,
    delivery: &str,
) -> rusqlite::Result<Option<DeliveryId>> {
    c.query_row(
        "SELECT delivery_id FROM lead_replies
         WHERE root_id = ?1 AND lead_id = ?2 AND delivery_id = ?3",
        params![root.0, lead.0, delivery],
        |r| r.get::<_, String>(0).map(DeliveryId),
    )
    .optional()
}

fn receipt_source(
    c: &Connection,
    root: &AgentId,
    lead: &AgentId,
    delivery: &DeliveryId,
) -> rusqlite::Result<Option<String>> {
    c.query_row(
        "SELECT json_extract(d.payload, '$.sourceMessageId')
         FROM lead_replies v JOIN deliveries d ON d.id = v.delivery_id
         WHERE v.root_id = ?1 AND v.lead_id = ?2 AND v.delivery_id = ?3",
        params![root.0, lead.0, delivery.0],
        |r| r.get(0),
    )
    .optional()
    .map(Option::flatten)
}

fn unique_source_delivery(
    c: &Connection,
    root: &AgentId,
    lead: &AgentId,
    source: &str,
) -> rusqlite::Result<Option<DeliveryId>> {
    let mut q = c.prepare(
        "SELECT v.delivery_id FROM lead_replies v JOIN deliveries d ON d.id = v.delivery_id
         WHERE v.root_id = ?1 AND v.lead_id = ?2
           AND json_extract(d.payload, '$.sourceMessageId') = ?3
         ORDER BY v.turn DESC LIMIT 2",
    )?;
    let mut rows = q.query(params![root.0, lead.0, source])?;
    let Some(first) = rows.next()? else {
        return Ok(None);
    };
    let id = DeliveryId(first.get(0)?);
    // Reused source IDs are not receipt identities, even with an ID hint.
    Ok(rows.next()?.is_none().then_some(id))
}

/// The receipt must already have been resolved for this key in this lane.
fn receipt_alias(
    c: &Connection,
    root: &AgentId,
    lead: &AgentId,
    key: &ChatBlockKey,
    receipt: &DeliveryId,
) -> rusqlite::Result<Option<ChatBlockKey>> {
    Ok(match key.kind {
        // The assistant lookup already proved source uniqueness.
        ChatBlockKind::Assistant => Some(ChatBlockKey {
            kind: ChatBlockKind::Settlement,
            id: receipt.0.clone(),
        }),
        ChatBlockKind::Settlement => {
            let Some(id) = receipt_source(c, root, lead, receipt)? else {
                return Ok(None);
            };
            let alias = ChatBlockKey {
                kind: ChatBlockKind::Assistant,
                id,
            };
            if alias.validate().is_ok()
                && unique_source_delivery(c, root, lead, &alias.id)?.as_ref() == Some(receipt)
            {
                Some(alias)
            } else {
                None
            }
        }
        ChatBlockKind::User | ChatBlockKind::ChildTool => None,
    })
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
                let mut value = block_state(tx, &p.id, key)?;
                if let Some(root) = &root
                    && let Some(receipt) = receipt_for_key(tx, root, &p.id, key)?
                {
                    if value.is_none()
                        && let Some(alias) = receipt_alias(tx, root, &p.id, key, &receipt)?
                    {
                        value = block_state(tx, &p.id, &alias)?;
                    }
                    if !deliveries.contains(&receipt) {
                        let item = exact_reply(tx, root, &p.id, &receipt)?;
                        deliveries.insert(receipt);
                        replies.extend(item);
                    }
                }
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
                        false,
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
            let receipt = if let Some(explicit) = &p.lead_receipt {
                let Some(root) = root.as_ref() else {
                    return Err(
                        "lead receipt is unavailable in the selected agent's live lane".into(),
                    );
                };
                if receipt_in_lane(tx, root, &p.id, &explicit.0)?.is_none() {
                    return Err(
                        "lead receipt is unavailable in the selected agent's live lane".into(),
                    );
                }
                let matches = match p.key.kind {
                    ChatBlockKind::Assistant => {
                        receipt_for_key(tx, root, &p.id, &p.key)?.as_ref() == Some(explicit)
                    }
                    ChatBlockKind::Settlement => explicit.0 == p.key.id,
                    ChatBlockKind::User | ChatBlockKind::ChildTool => false,
                };
                if !matches {
                    return Err("lead receipt does not match the chat block key".into());
                }
                Some(explicit.clone())
            } else if let Some(root) = root.as_ref() {
                receipt_for_key(tx, root, &p.id, &p.key)?
            } else {
                None
            };

            let alias = match (root.as_ref(), receipt.as_ref()) {
                (Some(root), Some(receipt)) => receipt_alias(tx, root, &p.id, &p.key, receipt)?,
                _ => None,
            };
            let mut changed = false;
            for key in std::iter::once(&p.key).chain(alias.as_ref()) {
                changed |= tx.execute(
                    "INSERT INTO chat_blocks(agent_id, kind, block_id, seen)
                     VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT(agent_id, kind, block_id)
                     DO UPDATE SET seen = excluded.seen
                     WHERE chat_blocks.seen <> excluded.seen",
                    params![p.id.0, kind_text(key.kind), key.id, p.seen],
                )? == 1;
            }
            if let (Some(root), Some(receipt)) = (root, receipt) {
                changed |= tx.execute(
                    "UPDATE lead_replies SET seen = ?4
                     WHERE root_id = ?1 AND lead_id = ?2 AND delivery_id = ?3 AND seen <> ?4",
                    params![root.0, p.id.0, receipt.0, p.seen],
                )? == 1;
            }
            Ok(changed)
        })
    }
}

/// Whether an exact tracked lead reply has an explicitly unread Quiet Chat
/// alias. Used only by the legacy batch `project.seeLeadReplies` path so a
/// delayed automatic receipt cannot override an explicit unread choice.
pub(super) fn explicit_unread_receipt(
    c: &Connection,
    root: &AgentId,
    lead: &AgentId,
    delivery: &DeliveryId,
) -> rusqlite::Result<bool> {
    let mut q = c.prepare(
        "SELECT b.kind = 'settlement', b.block_id
         FROM lead_replies v JOIN deliveries d ON d.id = v.delivery_id
         JOIN chat_blocks b ON b.agent_id = v.lead_id AND b.seen = 0
         WHERE v.root_id = ?1 AND v.lead_id = ?2 AND v.delivery_id = ?3
           AND ((b.kind = 'settlement' AND b.block_id = v.delivery_id)
             OR (b.kind = 'assistant' AND b.block_id = json_extract(d.payload, '$.sourceMessageId')))",
    )?;
    let mut rows = q.query(params![root.0, lead.0, delivery.0])?;
    let mut source = None;
    while let Some(row) = rows.next()? {
        if row.get::<_, bool>(0)? {
            return Ok(true);
        }
        source = Some(row.get::<_, String>(1)?);
    }
    Ok(match source {
        Some(source) => unique_source_delivery(c, root, lead, &source)?.as_ref() == Some(delivery),
        None => false,
    })
}

#[cfg(test)]
mod tests;
