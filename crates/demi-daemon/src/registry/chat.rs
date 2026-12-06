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
use demi_protocol::project::{LeadReply, LeadReplyHistoryItem};
use rusqlite::{Connection, OptionalExtension, params};

use super::{Registry, Role, from_json, to_json};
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

fn live_root(c: &Connection, lead: &AgentId) -> rusqlite::Result<Option<AgentId>> {
    c.query_row(
        "SELECT root.id FROM agents child JOIN agents root ON child.parent_id = root.id
         WHERE child.id = ?1 AND child.role = ?2 AND root.role = ?3 AND root.parent_id IS NULL",
        params![lead.0, to_json(&Role::Worker), to_json(&Role::Director)],
        |r| r.get::<_, String>(0).map(AgentId),
    )
    .optional()
}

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
        ChatBlockKind::Assistant => {
            let mut q = c.prepare(
                "SELECT v.delivery_id FROM lead_replies v JOIN deliveries d ON d.id = v.delivery_id
                 WHERE v.root_id = ?1 AND v.lead_id = ?2
                   AND json_extract(d.payload, '$.sourceMessageId') = ?3
                 ORDER BY v.turn DESC LIMIT 2",
            )?;
            let ids = q
                .query_map(params![root.0, lead.0, key.id], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            if ids.len() == 1 {
                Ok(ids.into_iter().next().map(DeliveryId))
            } else {
                // Reused source IDs are ambiguous: never infer a receipt or
                // alias one settlement to another.
                Ok(None)
            }
        }
        ChatBlockKind::Settlement => c
            .query_row(
                "SELECT delivery_id FROM lead_replies
                 WHERE root_id = ?1 AND lead_id = ?2 AND delivery_id = ?3",
                params![root.0, lead.0, key.id],
                |r| r.get::<_, String>(0).map(DeliveryId),
            )
            .optional(),
        ChatBlockKind::User | ChatBlockKind::ChildTool => Ok(None),
    }
}

fn receipt_exists(
    c: &Connection,
    root: &AgentId,
    lead: &AgentId,
    delivery: &DeliveryId,
) -> rusqlite::Result<bool> {
    c.query_row(
        "SELECT EXISTS(SELECT 1 FROM lead_replies
         WHERE root_id = ?1 AND lead_id = ?2 AND delivery_id = ?3)",
        params![root.0, lead.0, delivery.0],
        |r| r.get(0),
    )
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

fn source_is_unique(
    c: &Connection,
    root: &AgentId,
    lead: &AgentId,
    source: &str,
) -> rusqlite::Result<bool> {
    let count: i64 = c.query_row(
        "SELECT COUNT(*) FROM lead_replies v JOIN deliveries d ON d.id = v.delivery_id
         WHERE v.root_id = ?1 AND v.lead_id = ?2
           AND json_extract(d.payload, '$.sourceMessageId') = ?3",
        params![root.0, lead.0, source],
        |r| r.get(0),
    )?;
    Ok(count == 1)
}

fn canonical_keys(
    c: &Connection,
    root: &AgentId,
    lead: &AgentId,
    key: &ChatBlockKey,
    receipt: &DeliveryId,
) -> rusqlite::Result<Vec<ChatBlockKey>> {
    let Some(source) = receipt_source(c, root, lead, receipt)? else {
        return Ok(vec![key.clone()]);
    };
    if source.trim().is_empty()
        || source.len() > demi_protocol::chat::MAX_CHAT_KEY_ID_BYTES
        || !source_is_unique(c, root, lead, &source)?
    {
        return Ok(vec![key.clone()]);
    }
    let assistant = ChatBlockKey {
        kind: ChatBlockKind::Assistant,
        id: source,
    };
    let settlement = ChatBlockKey {
        kind: ChatBlockKind::Settlement,
        id: receipt.0.clone(),
    };
    let mut result = vec![key.clone()];
    for candidate in [assistant, settlement] {
        if !result.contains(&candidate) {
            result.push(candidate);
        }
    }
    Ok(result)
}

fn history_item(
    c: &Connection,
    root: &AgentId,
    lead: &AgentId,
    delivery: &DeliveryId,
) -> rusqlite::Result<Option<LeadReplyHistoryItem>> {
    c.query_row(
        "SELECT v.delivery_id, d.payload, v.seen
         FROM lead_replies v JOIN deliveries d ON d.id = v.delivery_id
         WHERE v.root_id = ?1 AND v.lead_id = ?2 AND v.delivery_id = ?3",
        params![root.0, lead.0, delivery.0],
        |r| {
            Ok(LeadReplyHistoryItem {
                reply: LeadReply {
                    id: DeliveryId(r.get(0)?),
                    result: from_json(&r.get::<_, String>(1)?)?,
                },
                seen: r.get(2)?,
            })
        },
    )
    .optional()
}

fn exact_lead_replies(
    c: &Connection,
    root: &AgentId,
    lead: &AgentId,
    keys: &[ChatBlockKey],
) -> rusqlite::Result<Vec<LeadReplyHistoryItem>> {
    let mut found = Vec::new();
    let mut seen = HashSet::new();
    for key in keys {
        let Some(delivery) = receipt_for_key(c, root, lead, key)? else {
            continue;
        };
        if seen.insert(delivery.clone())
            && let Some(item) = history_item(c, root, lead, &delivery)?
        {
            found.push(item);
        }
    }
    found.sort_by_key(|item| std::cmp::Reverse(item.reply.result.turn));
    Ok(found)
}

fn recent_lead_replies(
    c: &Connection,
    root: &AgentId,
    lead: &AgentId,
) -> rusqlite::Result<Vec<LeadReplyHistoryItem>> {
    let mut q = c.prepare(
        "SELECT v.delivery_id, d.payload, v.seen
         FROM lead_replies v JOIN deliveries d ON d.id = v.delivery_id
         WHERE v.root_id = ?1 AND v.lead_id = ?2
         ORDER BY v.turn DESC LIMIT ?3",
    )?;
    q.query_map(
        params![root.0, lead.0, MAX_CHAT_RECENT_LEAD_REPLIES as i64],
        |r| {
            Ok(LeadReplyHistoryItem {
                reply: LeadReply {
                    id: DeliveryId(r.get(0)?),
                    result: from_json(&r.get::<_, String>(1)?)?,
                },
                seen: r.get(2)?,
            })
        },
    )?
    .collect()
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
            for key in &p.keys {
                if !requested.insert(key.clone()) {
                    continue;
                }
                let mut value = block_state(tx, &p.id, key)?;
                if value.is_none()
                    && let Some(root) = &root
                    && let Some(receipt) = receipt_for_key(tx, root, &p.id, key)?
                {
                    for alias in canonical_keys(tx, root, &p.id, key, &receipt)? {
                        if alias != *key
                            && let Some(alias_value) = block_state(tx, &p.id, &alias)?
                        {
                            value = Some(alias_value);
                            break;
                        }
                    }
                }
                match value {
                    Some(true) => read.push(key.clone()),
                    Some(false) => unread.push(key.clone()),
                    None => {}
                }
            }
            let lead = match root {
                Some(root_id) => Some(ChatLeadState {
                    root_id: root_id.clone(),
                    replies: exact_lead_replies(tx, &root_id, &p.id, &p.keys)?,
                    recent: recent_lead_replies(tx, &root_id, &p.id)?,
                }),
                None => None,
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
                if !receipt_exists(tx, root, &p.id, explicit)? {
                    return Err(
                        "lead receipt is unavailable in the selected agent's live lane".into(),
                    );
                }
                let source = receipt_source(tx, root, &p.id, explicit)?;
                let matches = match p.key.kind {
                    ChatBlockKind::Assistant => {
                        source.as_deref() == Some(p.key.id.as_str())
                            && receipt_for_key(tx, root, &p.id, &p.key)?.as_ref() == Some(explicit)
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

            let aliases = match (root.as_ref(), receipt.as_ref()) {
                (Some(root), Some(receipt)) => canonical_keys(tx, root, &p.id, &p.key, receipt)?,
                _ => vec![p.key.clone()],
            };
            let mut changed = false;
            for key in aliases {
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
    c.query_row(
        "SELECT EXISTS(
           SELECT 1 FROM lead_replies v JOIN deliveries d ON d.id = v.delivery_id
           JOIN chat_blocks b ON b.agent_id = v.lead_id AND b.seen = 0
           WHERE v.root_id = ?1 AND v.lead_id = ?2 AND v.delivery_id = ?3
             AND ((b.kind = 'settlement' AND b.block_id = v.delivery_id)
               OR (b.kind = 'assistant'
                   AND b.block_id = json_extract(d.payload, '$.sourceMessageId')
                   AND 1 = (SELECT COUNT(*)
                     FROM lead_replies other
                     JOIN deliveries other_d ON other_d.id = other.delivery_id
                     WHERE other.root_id = v.root_id AND other.lead_id = v.lead_id
                       AND json_extract(other_d.payload, '$.sourceMessageId') = b.block_id))))",
        params![root.0, lead.0, delivery.0],
        |r| r.get(0),
    )
}

#[cfg(test)]
mod tests;
