//! A blocked report can need owner attention independently of its delivery,
//! transcript read state or Updates. Never reconstruct candidates from history.

use demi_protocol::agent::{ReportOutcome, Role};
use demi_protocol::authority::{ProjectAuthority, ProjectHandler};
use demi_protocol::delivery::AgentResult;
use demi_protocol::ids::{AgentId, DeliveryId};
use demi_protocol::project::{BlockedHandoff, HandoffTarget};
use rusqlite::{Connection, OptionalExtension, params};

use super::{Registry, Result, from_json, to_json};

const BODY_CAP: usize = 4 * 1024;

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct PendingHandoff {
    pub target: HandoffTarget,
    pub private: bool,
    pub visible: bool,
}

// Start at the sparse candidate index, never a scan of settlement history.
// The result's lane and privacy are frozen. The handler and epoch are current:
// an untransferred direct lead is delegated at revision zero (authority_on).
// Require the latest turn even if an older daemon wrote the newer settlement.
const CANDIDATES: &str = "
    SELECT h.lead_id, r.source_root_id, COALESCE(p.revision,0), COALESCE(p.held,0),
           h.result_id, r.turn, h.visible, private.lead_id IS NOT NULL
    FROM project_blocked_handoffs h
    CROSS JOIN turn_results r ON r.id=h.result_id AND r.worker_id=h.lead_id
    CROSS JOIN project_report_receipts report ON report.result_id=h.result_id
    CROSS JOIN agents lead ON lead.id=h.lead_id AND lead.parent_id=r.source_root_id
    CROSS JOIN agents root ON root.id=lead.parent_id AND root.parent_id IS NULL AND root.depth=0
    LEFT JOIN project_authority p ON p.lead_id=h.lead_id
    LEFT JOIN project_private_results private ON private.result_id=h.result_id
    WHERE report.outcome=?1 AND lead.role=?2 AND root.role=?3
      AND r.source_root_id=r.source_parent_id
      AND (p.director_id IS NULL OR p.director_id=root.id)
      AND (private.lead_id IS NULL OR private.lead_id=h.lead_id)
      AND NOT EXISTS(SELECT 1 FROM turn_results newer
                     WHERE newer.worker_id=h.lead_id AND newer.turn>r.turn)";

fn decode(r: &rusqlite::Row<'_>) -> rusqlite::Result<PendingHandoff> {
    Ok(PendingHandoff {
        target: HandoffTarget {
            authority: ProjectAuthority {
                lead_id: AgentId(r.get(0)?),
                director_id: AgentId(r.get(1)?),
                revision: r.get::<_, i64>(2)? as u64,
                handler: if r.get(3)? {
                    ProjectHandler::Owner
                } else {
                    ProjectHandler::Director
                },
            },
            delivery_id: DeliveryId(r.get(4)?),
            turn: r.get(5)?,
        },
        visible: r.get(6)?,
        private: r.get(7)?,
    })
}

fn candidate(c: &Connection, lead: &AgentId) -> rusqlite::Result<Option<PendingHandoff>> {
    c.prepare_cached(&format!("{CANDIDATES} AND h.lead_id=?4"))?
        .query_row(
            params![
                to_json(&ReportOutcome::Blocked),
                to_json(&Role::Worker),
                to_json(&Role::Director),
                lead.0,
            ],
            decode,
        )
        .optional()
}

pub(super) fn supersede(c: &Connection, lead: &AgentId) -> rusqlite::Result<bool> {
    Ok(c.execute(
        "DELETE FROM project_blocked_handoffs WHERE lead_id=?1",
        [&lead.0],
    )? == 1)
}

impl Registry {
    pub(crate) fn supersede_handoff(&self, lead: &AgentId) -> Result<bool> {
        self.with(|c| supersede(c, lead))
    }

    pub(crate) fn handoff_pending(&self, lead: &AgentId) -> Result<bool> {
        self.with(|c| Ok(candidate(c, lead)?.is_some()))
    }

    /// Include deferred candidates and the exact result's private marker,
    /// without loading any result bodies or depending on claim state.
    pub(crate) fn pending_handoffs(&self) -> Result<Vec<PendingHandoff>> {
        self.with(|c| {
            c.prepare_cached(&format!("{CANDIDATES} ORDER BY h.rowid"))?
                .query_map(
                    params![
                        to_json(&ReportOutcome::Blocked),
                        to_json(&Role::Worker),
                        to_json(&Role::Director),
                    ],
                    decode,
                )?
                .collect()
        })
    }

    /// Only the first exact deferred -> visible transition can signal a new
    /// need for the owner. A delayed routing check is harmless.
    pub(crate) fn reveal_handoff(&self, target: &HandoffTarget) -> Result<bool> {
        self.with_tx(|tx| {
            if !candidate(tx, &target.authority.lead_id)?
                .is_some_and(|item| !item.visible && item.target == *target)
            {
                return Ok(false);
            }
            Ok(tx.execute(
                "UPDATE project_blocked_handoffs SET visible=1 WHERE result_id=?1 AND visible=0",
                [&target.delivery_id.0],
            )? == 1)
        })
    }

    pub(crate) fn dismiss_handoff(&self, target: &HandoffTarget) -> Result<()> {
        self.with_tx(|tx| {
            if !candidate(tx, &target.authority.lead_id)?
                .is_some_and(|item| item.visible && item.target == *target)
            {
                return Err(
                    "This handoff changed or is no longer pending. Check Inbox again.".into(),
                );
            }
            tx.execute(
                "DELETE FROM project_blocked_handoffs WHERE result_id=?1",
                [&target.delivery_id.0],
            )?;
            Ok(())
        })
    }

    /// Owner roster only. Never load the body while still deferred.
    pub(crate) fn blocked_handoff(&self, lead: &AgentId) -> Result<Option<BlockedHandoff>> {
        self.with_tx(|tx| {
            let Some(item) = candidate(tx, lead)?.filter(|item| item.visible) else {
                return Ok(None);
            };
            // The receipt already proves the first line. Use the bounded
            // canonical prefix, not full_text on every roster refresh. The
            // prefix alone need not contain the first nonblank body byte.
            let (result, session): (AgentResult, _) = tx.query_row(
                "SELECT r.payload, a.session_ref FROM turn_results r
                 JOIN agents a ON a.id=r.worker_id WHERE r.id=?1",
                [&item.target.delivery_id.0],
                |r| {
                    Ok((
                        from_json(&r.get::<_, String>(0)?)?,
                        from_json(&r.get::<_, String>(1)?)?,
                    ))
                },
            )?;
            if result.session.as_ref() != Some(&session) {
                return Ok(None);
            }
            let (_, body) = result
                .text
                .split_once('\n')
                .ok_or("verified handoff text is unavailable")?;
            Ok(Some(BlockedHandoff {
                target: item.target,
                body: body[..body.floor_char_boundary(BODY_CAP)].to_owned(),
                truncated: result.truncated || body.len() > BODY_CAP,
                private: item.private,
            }))
        })
    }
}
