//! Exact evidence for one worker result on its immediate worker-parent lane.
//!
//! Unlike ordinary delivery routing, this ledger is written only for a new,
//! successful canonical settlement with a typed source message ID. It freezes
//! the actual edge and director root at settlement. Use rechecks the same
//! ancestry and exact delivery; legacy or reparented rows remain unlabelled.

use demi_protocol::agent::Role;
use demi_protocol::delivery::{AgentResult, TurnStatus};
use demi_protocol::ids::{AgentId, DeliveryId};
use rusqlite::OptionalExtension;

use super::{Connection, Registry, Result, from_json, params, to_json};

pub(super) const DDL: &str = "
CREATE TABLE IF NOT EXISTS child_results(
  root_id TEXT NOT NULL, parent_id TEXT NOT NULL, child_id TEXT NOT NULL,
  turn INTEGER NOT NULL, delivery_id TEXT NOT NULL UNIQUE,
  source_message_id TEXT NOT NULL,
  PRIMARY KEY(root_id, parent_id, child_id, turn),
  UNIQUE(child_id, source_message_id));
CREATE INDEX IF NOT EXISTS child_results_edge
  ON child_results(parent_id, child_id, delivery_id);
";

// AgentRecord.depth is a u8, so 255 parent edges is the maximum valid path.
const MAX_ANCESTRY_EDGES: i64 = u8::MAX as i64;

/// Resolve a current parent/child worker edge to its parentless director root.
/// Walking is bounded even if corrupt registry data contains a cycle.
fn live_root_for_edge(
    c: &Connection,
    parent: &AgentId,
    child: &AgentId,
) -> rusqlite::Result<Option<AgentId>> {
    c.query_row(
        "WITH RECURSIVE ancestors(id,parent_id,role,steps) AS (
           SELECT id,parent_id,role,0 FROM agents WHERE id=?1 AND role=?2
           UNION ALL
           SELECT ancestor.id,ancestor.parent_id,ancestor.role,ancestors.steps+1
           FROM agents ancestor JOIN ancestors ON ancestor.id=ancestors.parent_id
           WHERE ancestors.role=?2 AND ancestors.steps<?3
         )
         SELECT root.id
         FROM agents child
         JOIN agents parent ON parent.id=child.parent_id AND parent.id=?1 AND parent.role=?2
         JOIN ancestors root ON root.role=?4 AND root.parent_id IS NULL
         WHERE child.id=?5 AND child.role=?2
         LIMIT 1",
        params![
            parent.0,
            to_json(&Role::Worker),
            MAX_ANCESTRY_EDGES,
            to_json(&Role::Director),
            child.0
        ],
        |row| row.get::<_, String>(0).map(AgentId),
    )
    .optional()
}

fn source(result: &AgentResult) -> Option<&str> {
    result.source_message_id.as_deref().filter(|id| {
        !id.trim().is_empty()
            && result.status == TurnStatus::Done
            && result.error.is_none()
            && !result.text.trim().is_empty()
    })
}

/// These are the delivery fields just inserted in the same transaction. The
/// destination may be stale: verify the live edge before freezing anything.
pub(super) fn record(
    c: &Connection,
    destination: Option<&AgentId>,
    delivery: &str,
    result: &AgentResult,
) -> rusqlite::Result<()> {
    let (Some(parent), Some(source_message_id)) = (destination, source(result)) else {
        return Ok(());
    };
    let Some(root_id) = live_root_for_edge(c, parent, &result.id)? else {
        return Ok(());
    };

    c.execute(
        "INSERT OR IGNORE INTO child_results(
             root_id, parent_id, child_id, turn, delivery_id, source_message_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            root_id.0,
            parent.0,
            result.id.0,
            result.turn,
            delivery,
            source_message_id
        ],
    )?;
    Ok(())
}

/// Clear evidence when any participant is removed. This is independent of
/// delivery deletion, which is keyed only by the worker.
pub(super) fn remove_agent(c: &Connection, id: &AgentId) -> rusqlite::Result<()> {
    c.execute(
        "DELETE FROM child_results WHERE root_id=?1 OR parent_id=?1 OR child_id=?1",
        [&id.0],
    )?;
    Ok(())
}

impl Registry {
    /// Is this exact successful child settlement still on the frozen live
    /// director ancestry and direct parent/child edge? Provenance is display-
    /// only; any query failure is returned so callers can fail closed.
    pub(crate) fn exact_live_child_result(
        &self,
        parent: &AgentId,
        child: &AgentId,
        delivery: &DeliveryId,
    ) -> Result<bool> {
        self.with_tx(|tx| {
            // Indexed miss first: a legacy delivery is not evidence and does
            // not need an ancestry walk. Decode only after confirming the edge.
            let Some((root, source_id, turn, payload)): Option<(String, String, i64, String)> = tx
                .query_row(
                    "SELECT frozen.root_id, frozen.source_message_id, frozen.turn, d.payload
                     FROM child_results frozen
                     JOIN deliveries d ON d.id=frozen.delivery_id AND d.turn=frozen.turn
                       AND d.worker_id=frozen.child_id AND d.parent_id=frozen.parent_id
                     WHERE frozen.parent_id=?1 AND frozen.child_id=?2 AND frozen.delivery_id=?3",
                    params![parent.0, child.0, delivery.0],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
                )
                .optional()?
            else {
                return Ok(false);
            };
            if root.is_empty() || live_root_for_edge(tx, parent, child)? != Some(AgentId(root)) {
                return Ok(false);
            }
            let result: AgentResult = from_json(&payload)?;
            Ok(result.id == *child
                && i64::from(result.turn) == turn
                && source(&result) == Some(source_id.as_str()))
        })
    }
}

#[cfg(test)]
mod tests;
