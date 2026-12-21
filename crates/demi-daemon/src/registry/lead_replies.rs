//! Owner attention index, deliberately independent of parent delivery/claim state.
//! Rows point to canonical result payloads; neither agent messages nor open requests
//! are settlements. A missing row is *not* evidence that the owner has read it.

use demi_protocol::agent::ReportOutcome;
use demi_protocol::project::{
    LeadRepliesParams, LeadReply, LeadReplyHistoryItem, LeadReplyHistoryPage, MAX_LEAD_REPLY_BATCH,
    SeeLeadRepliesParams,
};

use super::result_sources::live_root;
use super::{
    AgentId, ChatWriteError, Connection, DeliveryId, OptionalExtension, Registry, Result, Role,
    from_json, opt_json, params, to_json,
};

pub(super) const DDL: &str = "
CREATE TABLE IF NOT EXISTS lead_reply_attention(
  result_id TEXT PRIMARY KEY NOT NULL REFERENCES turn_results(id) ON DELETE CASCADE,
  seen INTEGER NOT NULL DEFAULT 0 CHECK(seen IN (0, 1)));
CREATE INDEX IF NOT EXISTS lead_reply_attention_unseen ON lead_reply_attention(result_id)
  WHERE seen=0;
CREATE VIEW IF NOT EXISTS lead_reply_rows AS
  SELECT r.id, r.source_root_id AS root_id, r.worker_id AS lead_id, r.turn, r.payload, a.seen
  FROM lead_reply_attention a JOIN turn_results r ON r.id=a.result_id
  WHERE r.source_root_id=r.source_parent_id;
";

fn in_live_lane(c: &Connection, root: &AgentId, lead: &AgentId) -> rusqlite::Result<bool> {
    Ok(live_root(c, lead)?.as_ref() == Some(root))
}

const LANE_UNAVAILABLE: &str = "project lead lane is unavailable";

// Start with the partial unseen index once, not the entire root's
// settlement history once per child. CROSS JOIN fixes this loop order.
const NEW_LEADS: &str = "SELECT DISTINCT child.id FROM lead_reply_attention a
    CROSS JOIN turn_results r ON r.id=a.result_id
    JOIN agents child ON child.id=r.worker_id
    WHERE a.seen=0 AND r.source_root_id=?1 AND r.source_parent_id=?1
      AND child.parent_id=?1 AND child.role=?2 ORDER BY child.id";

const REPLY_ROWS: &str = "SELECT id, payload, seen FROM lead_reply_rows
    WHERE root_id=?1 AND lead_id=?2";

fn decode_reply(r: &rusqlite::Row<'_>) -> rusqlite::Result<LeadReplyHistoryItem> {
    Ok(LeadReplyHistoryItem {
        reply: LeadReply {
            id: DeliveryId(r.get(0)?),
            result: from_json(&r.get::<_, String>(1)?)?,
        },
        seen: r.get(2)?,
    })
}

pub(super) fn exact_reply(
    c: &Connection,
    root: &AgentId,
    lead: &AgentId,
    delivery: &DeliveryId,
) -> rusqlite::Result<Option<LeadReplyHistoryItem>> {
    c.query_row(
        &format!("{REPLY_ROWS} AND id=?3"),
        params![root.0, lead.0, delivery.0],
        decode_reply,
    )
    .optional()
}

/// Only chat's exact, lane-verified links need report presentation metadata.
pub(super) fn exact_reply_with_report(
    c: &Connection,
    root: &AgentId,
    lead: &AgentId,
    delivery: &DeliveryId,
) -> rusqlite::Result<Option<(LeadReplyHistoryItem, Option<ReportOutcome>)>> {
    c.prepare_cached(
        "SELECT reply.id, reply.payload, reply.seen, report.outcome
         FROM lead_reply_rows reply
         LEFT JOIN project_report_receipts report ON report.result_id=reply.id
         WHERE reply.root_id=?1 AND reply.lead_id=?2 AND reply.id=?3",
    )?
    .query_row(params![root.0, lead.0, delivery.0], |r| {
        Ok((decode_reply(r)?, opt_json(r.get(3)?)?))
    })
    .optional()
}

fn history_query(c: &Connection) -> rusqlite::Result<rusqlite::Statement<'_>> {
    c.prepare(&format!(
        "{REPLY_ROWS} AND turn<?3 ORDER BY turn DESC LIMIT ?4"
    ))
}

pub(super) fn bounded_replies(
    c: &Connection,
    root: &AgentId,
    lead: &AgentId,
    before_turn: i64,
    limit: usize,
) -> rusqlite::Result<Vec<LeadReplyHistoryItem>> {
    let mut q = history_query(c)?;
    q.query_map(
        params![root.0, lead.0, before_turn, limit as i64],
        decode_reply,
    )?
    .collect()
}

pub(super) fn receipt_in_lane(
    c: &Connection,
    root: &AgentId,
    lead: &AgentId,
    id: &DeliveryId,
) -> rusqlite::Result<bool> {
    c.query_row(
        "SELECT EXISTS(SELECT 1 FROM lead_reply_rows WHERE root_id=?1 AND lead_id=?2 AND id=?3)",
        params![root.0, lead.0, id.0],
        |r| r.get(0),
    )
}

/// The caller has already verified the receipt's exact live lane in this transaction.
pub(super) fn mark_seen(c: &Connection, id: &DeliveryId, seen: bool) -> rusqlite::Result<bool> {
    Ok(c.execute(
        "UPDATE lead_reply_attention SET seen=?2 WHERE result_id=?1 AND seen<>?2",
        params![id.0, seen],
    )? == 1)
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
            let mut q = tx.prepare(NEW_LEADS)?;
            Ok(q.query_map(params![root.0, to_json(&Role::Worker)], |r| {
                r.get::<_, String>(0).map(AgentId)
            })?
            .collect::<rusqlite::Result<_>>()?)
        })
    }

    pub(crate) fn lead_reply_history(&self, p: LeadRepliesParams) -> Result<LeadReplyHistoryPage> {
        self.with_tx(|tx| {
            if !in_live_lane(tx, &p.root_id, &p.lead_id)? {
                return Err(LANE_UNAVAILABLE.into());
            }
            let boundary = match p.before {
                None => i64::MAX,
                Some(id) => tx
                    .query_row(
                        "SELECT turn FROM lead_reply_rows
                         WHERE root_id=?1 AND lead_id=?2 AND id=?3",
                        params![p.root_id.0, p.lead_id.0, id.0],
                        |r| r.get::<_, i64>(0),
                    )
                    .optional()?
                    .ok_or("lead reply cursor is unavailable in this lane")?,
            };
            let mut replies = bounded_replies(
                tx,
                &p.root_id,
                &p.lead_id,
                boundary,
                MAX_LEAD_REPLY_BATCH + 1,
            )?;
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

    /// Return whether any unseen row became seen, only after the transaction commits.
    pub(crate) fn see_lead_replies(
        &self,
        p: &SeeLeadRepliesParams,
    ) -> std::result::Result<bool, ChatWriteError> {
        if p.ids.len() > MAX_LEAD_REPLY_BATCH {
            return Err(ChatWriteError::Refused(format!(
                "at most {MAX_LEAD_REPLY_BATCH} lead reply IDs may be marked at once"
            )));
        }
        self.transaction(|tx| {
            if !in_live_lane(tx, &p.root_id, &p.lead_id)? {
                return Err(ChatWriteError::Refused(LANE_UNAVAILABLE.into()));
            }
            // Check every ID before writing any receipt. A bad later ID can
            // then prove no effect without relying on a successful rollback.
            let mut eligible = Vec::new();
            for id in &p.ids {
                let reply = exact_reply(tx, &p.root_id, &p.lead_id, id)?.ok_or_else(|| {
                    ChatWriteError::Refused("lead reply ID is unavailable in this lane".into())
                })?;
                if super::chat::can_passively_read(tx, &p.lead_id, &reply)? {
                    eligible.push(id);
                }
            }
            let mut changed = false;
            for id in eligible {
                changed |= mark_seen(tx, id, true)?;
            }
            Ok(changed)
        })
    }
}

#[cfg(test)]
mod tests;
