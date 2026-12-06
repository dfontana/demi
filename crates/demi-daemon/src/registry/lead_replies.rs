//! Owner attention index, deliberately independent of parent delivery/claim state.
//! Rows point to canonical result payloads; neither agent messages nor open requests
//! are settlements. A missing row is *not* evidence that the owner has read it.

use demi_protocol::project::{
    LeadRepliesParams, LeadReply, LeadReplyHistoryItem, LeadReplyHistoryPage, LeadReplyPage,
    MAX_LEAD_REPLY_BATCH, SeeLeadRepliesParams, SetLeadReplySeenParams,
};

use super::{
    AgentId, Connection, DeliveryId, OptionalExtension, Registry, Result, Role, TxError, from_json,
    params, to_json,
};

pub(super) const DDL: &str = "
CREATE TABLE IF NOT EXISTS lead_replies(
  root_id TEXT NOT NULL, lead_id TEXT NOT NULL, turn INTEGER NOT NULL,
  delivery_id TEXT NOT NULL UNIQUE, seen INTEGER NOT NULL DEFAULT 0 CHECK(seen IN (0, 1)),
  PRIMARY KEY(root_id, lead_id, turn));
CREATE INDEX IF NOT EXISTS lead_replies_unseen ON lead_replies(root_id, lead_id, turn)
  WHERE seen=0;
";

/// Determine the live lane by relation, never by name, workspace or depth alone.
fn live_root(c: &Connection, lead: &AgentId) -> rusqlite::Result<Option<AgentId>> {
    c.query_row(
        "SELECT root.id FROM agents child JOIN agents root ON child.parent_id = root.id
         WHERE child.id = ?1 AND child.role = ?2 AND root.role = ?3 AND root.parent_id IS NULL",
        params![lead.0, to_json(&Role::Worker), to_json(&Role::Director)],
        |r| r.get::<_, String>(0).map(AgentId),
    )
    .optional()
}

fn require_lane(
    c: &Connection,
    root: &AgentId,
    lead: &AgentId,
) -> std::result::Result<(), TxError> {
    if live_root(c, lead)?.as_ref() != Some(root) {
        return Err("project lead lane is unavailable".into());
    }
    Ok(())
}

/// Called only for a newly inserted, nonempty successful reply in the settlement
/// transaction. Root replacement can rewrite deliveries.parent_id later, so we
/// freeze source-lane membership *here*. The actor may already hold an older
/// parent snapshot for delivery. Neither fact establishes receipt by a director.
pub(super) fn record(
    c: &Connection,
    lead: &AgentId,
    turn: u32,
    delivery: &str,
) -> rusqlite::Result<()> {
    if let Some(root) = live_root(c, lead)? {
        c.execute(
            "INSERT INTO lead_replies(root_id, lead_id, turn, delivery_id) VALUES (?1, ?2, ?3, ?4)",
            params![root.0, lead.0, turn, delivery],
        )?;
    }
    Ok(())
}

impl Registry {
    /// A Boolean per current child, without counting or decoding result payloads.
    pub(crate) fn new_lead_replies(&self, root: &AgentId) -> Result<Vec<AgentId>> {
        self.with_tx(|tx| {
            let root_exists: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM agents WHERE id=?1 AND role=?2 AND parent_id IS NULL)",
                params![root.0, to_json(&Role::Director)],
                |r| r.get(0),
            )?;
            if !root_exists {
                return Err("project director is unavailable".into());
            }
            let mut q = tx.prepare(
                "SELECT child.id FROM agents child WHERE child.parent_id=?1 AND child.role=?2
                 AND EXISTS (SELECT 1 FROM lead_replies v
                             WHERE v.root_id=?1 AND v.lead_id=child.id AND v.seen=0)
                 ORDER BY child.id",
            )?;
            Ok(q.query_map(params![root.0, to_json(&Role::Worker)], |r| {
                r.get::<_, String>(0).map(AgentId)
            })?
            .collect::<rusqlite::Result<_>>()?)
        })
    }

    pub(crate) fn lead_replies(&self, p: LeadRepliesParams) -> Result<LeadReplyPage> {
        self.with_tx(|tx| {
            require_lane(tx, &p.root_id, &p.lead_id)?;
            let boundary = match p.before {
                None => i64::MAX,
                Some(id) => tx
                    .query_row(
                        "SELECT turn FROM lead_replies
                         WHERE root_id=?1 AND lead_id=?2 AND delivery_id=?3",
                        params![p.root_id.0, p.lead_id.0, id.0],
                        |r| r.get::<_, i64>(0),
                    )
                    .optional()?
                    .ok_or("lead reply cursor is unavailable in this lane")?,
            };
            let mut q = tx.prepare(
                "SELECT v.delivery_id, d.payload
                 FROM lead_replies v JOIN deliveries d ON v.delivery_id=d.id
                 WHERE v.root_id=?1 AND v.lead_id=?2 AND v.seen=0 AND v.turn<?3
                 ORDER BY v.turn DESC LIMIT ?4",
            )?;
            let mut replies = q
                .query_map(
                    params![
                        p.root_id.0,
                        p.lead_id.0,
                        boundary,
                        MAX_LEAD_REPLY_BATCH as i64 + 1
                    ],
                    |r| {
                        Ok(LeadReply {
                            id: DeliveryId(r.get(0)?),
                            result: from_json(&r.get::<_, String>(1)?)?,
                        })
                    },
                )?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let older_before = if replies.len() > MAX_LEAD_REPLY_BATCH {
                replies.truncate(MAX_LEAD_REPLY_BATCH);
                replies.last().map(|r| r.id.clone())
            } else {
                None
            };
            Ok(LeadReplyPage {
                replies,
                older_before,
            })
        })
    }

    pub(crate) fn lead_reply_history(&self, p: LeadRepliesParams) -> Result<LeadReplyHistoryPage> {
        self.with_tx(|tx| {
            require_lane(tx, &p.root_id, &p.lead_id)?;
            let boundary = match p.before {
                None => i64::MAX,
                Some(id) => tx
                    .query_row(
                        "SELECT turn FROM lead_replies
                         WHERE root_id=?1 AND lead_id=?2 AND delivery_id=?3",
                        params![p.root_id.0, p.lead_id.0, id.0],
                        |r| r.get::<_, i64>(0),
                    )
                    .optional()?
                    .ok_or("lead reply cursor is unavailable in this lane")?,
            };
            let mut q = tx.prepare(
                "SELECT v.delivery_id, d.payload, v.seen
                 FROM lead_replies v JOIN deliveries d ON v.delivery_id=d.id
                 WHERE v.root_id=?1 AND v.lead_id=?2 AND v.turn<?3
                 ORDER BY v.turn DESC LIMIT ?4",
            )?;
            let mut replies = q
                .query_map(
                    params![
                        p.root_id.0,
                        p.lead_id.0,
                        boundary,
                        MAX_LEAD_REPLY_BATCH as i64 + 1
                    ],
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
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let older_before = if replies.len() > MAX_LEAD_REPLY_BATCH {
                replies.truncate(MAX_LEAD_REPLY_BATCH);
                replies.last().map(|r| r.reply.id.clone())
            } else {
                None
            };
            Ok(LeadReplyHistoryPage {
                replies,
                older_before,
            })
        })
    }

    /// Set the receipt for one tracked reply to an exact desired state. The
    /// lane check, membership check and write share a transaction.
    pub(crate) fn set_lead_reply_seen(&self, p: &SetLeadReplySeenParams) -> Result<bool> {
        self.with_tx(|tx| {
            require_lane(tx, &p.root_id, &p.lead_id)?;
            let state = i64::from(p.seen);
            let changed = tx.execute(
                "UPDATE lead_replies SET seen=?4
                 WHERE root_id=?1 AND lead_id=?2 AND delivery_id=?3 AND seen<>?4",
                params![p.root_id.0, p.lead_id.0, p.id.0, state],
            )?;
            if changed == 1 {
                return Ok(true);
            }
            let exists: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM lead_replies
                 WHERE root_id=?1 AND lead_id=?2 AND delivery_id=?3)",
                params![p.root_id.0, p.lead_id.0, p.id.0],
                |r| r.get(0),
            )?;
            if !exists {
                return Err("lead reply ID is unavailable in this lane".into());
            }
            Ok(false)
        })
    }

    /// Return whether any unseen row became seen, only after the transaction commits.
    pub(crate) fn see_lead_replies(&self, p: &SeeLeadRepliesParams) -> Result<bool> {
        if p.ids.len() > MAX_LEAD_REPLY_BATCH {
            return Err(format!(
                "at most {MAX_LEAD_REPLY_BATCH} lead reply IDs may be marked at once"
            ));
        }
        self.with_tx(|tx| {
            require_lane(tx, &p.root_id, &p.lead_id)?;
            let mut mark = tx.prepare(
                "UPDATE lead_replies SET seen=1
                 WHERE root_id=?1 AND lead_id=?2 AND delivery_id=?3 AND seen=0",
            )?;
            let mut exists = tx.prepare(
                "SELECT EXISTS(SELECT 1 FROM lead_replies
                 WHERE root_id=?1 AND lead_id=?2 AND delivery_id=?3)",
            )?;
            let mut changed = false;
            for id in &p.ids {
                let scope = params![p.root_id.0, p.lead_id.0, id.0];
                if super::chat::explicit_unread_receipt(tx, &p.root_id, &p.lead_id, id)? {
                    if !exists.query_row(scope, |r| r.get::<_, bool>(0))? {
                        return Err("lead reply ID is unavailable in this lane".into());
                    }
                    // `project.seeLeadReplies` is an automatic receipt. A
                    // deliberate Quiet Chat unread choice wins, while rows
                    // without that explicit choice retain legacy behavior.
                    continue;
                }
                if mark.execute(scope)? == 1 {
                    changed = true;
                } else if !exists.query_row(scope, |r| r.get::<_, bool>(0))? {
                    return Err("lead reply ID is unavailable in this lane".into());
                }
            }
            Ok(changed)
        })
    }

    /// Qualify an entire typed batch before labelling it as project-only. Neither
    /// the rendered envelope nor a retargeted delivery proves source membership.
    /// Seen receipts and claim state are irrelevant to provenance.
    pub(crate) fn all_in_live_lead_lane(
        &self,
        root: &AgentId,
        lead: &AgentId,
        deliveries: &[DeliveryId],
    ) -> Result<bool> {
        self.with_tx(|tx| {
            if deliveries.is_empty() || live_root(tx, lead)?.as_ref() != Some(root) {
                return Ok(false);
            }
            let mut q = tx.prepare(
                "SELECT EXISTS(SELECT 1 FROM lead_replies v JOIN deliveries d ON v.delivery_id=d.id
                 WHERE v.root_id=?1 AND v.lead_id=?2 AND v.delivery_id=?3 AND d.parent_id=?1)",
            )?;
            for id in deliveries {
                if !q.query_row(params![root.0, lead.0, id.0], |r| r.get::<_, bool>(0))? {
                    return Ok(false);
                }
            }
            Ok(true)
        })
    }
}

#[cfg(test)]
mod tests;
