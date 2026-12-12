//! The single settle-time mapping from a result to its frozen source edge.
//! The result owns its worker, turn and optional assistant identity. The edge
//! owns the immediate parent and director root, never the mutable route.

use demi_protocol::agent::Role;
use demi_protocol::delivery::{AgentResult, TurnStatus};
use demi_protocol::ids::{AgentId, DeliveryId};
use rusqlite::OptionalExtension;

use super::{Connection, Registry, Result, params, to_json};

/// An optional pair on the immutable turn. It has no lifetime of its own.
pub(super) struct SourceEdge {
    pub root: AgentId,
    pub parent: AgentId,
}

/// Determine the live lane by relation, never by name, workspace or depth alone.
pub(super) fn live_root(c: &Connection, lead: &AgentId) -> rusqlite::Result<Option<AgentId>> {
    c.query_row(
        "SELECT root.id FROM agents child JOIN agents root ON child.parent_id = root.id
         WHERE child.id = ?1 AND child.role = ?2 AND root.role = ?3 AND root.parent_id IS NULL",
        params![lead.0, to_json(&Role::Worker), to_json(&Role::Director)],
        |r| r.get::<_, String>(0).map(AgentId),
    )
    .optional()
}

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

/// A direct lead uses the registered parent at settlement, even if its
/// routing snapshot is stale. A nested worker needs a canonical source and
/// an exact match between the actor's destination and the registered edge.
pub(super) fn resolve(
    c: &Connection,
    destination: Option<&AgentId>,
    result: &AgentResult,
    full_text: &str,
) -> rusqlite::Result<Option<SourceEdge>> {
    if result.status != TurnStatus::Done || full_text.trim().is_empty() {
        return Ok(None);
    }
    if let Some(root) = live_root(c, &result.id)? {
        return Ok(Some(SourceEdge {
            parent: root.clone(),
            root,
        }));
    }
    let (Some(parent), Some(source)) = (destination, result.source_message_id.as_deref()) else {
        return Ok(None);
    };
    if source.trim().is_empty() || result.error.is_some() || result.text.trim().is_empty() {
        return Ok(None);
    }
    let Some(root) = live_root_for_edge(c, parent, &result.id)? else {
        return Ok(None);
    };
    // A reused assistant identity cannot establish another nested witness.
    let reused: bool = c.query_row(
        "SELECT EXISTS(SELECT 1 FROM turn_results
         WHERE worker_id=?1 AND source_message_id=?2 AND source_root_id<>source_parent_id)",
        params![result.id.0, source],
        |r| r.get(0),
    )?;
    Ok((!reused).then(|| SourceEdge {
        root,
        parent: parent.clone(),
    }))
}

impl Registry {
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
                "SELECT EXISTS(SELECT 1 FROM turn_results r
                 JOIN result_routes route ON route.result_id=r.id AND route.parent_id=r.source_parent_id
                 WHERE r.source_root_id=?1 AND r.source_parent_id=?1 AND r.worker_id=?2 AND r.id=?3)",
            )?;
            for id in deliveries {
                if !q.query_row(params![root.0, lead.0, id.0], |r| r.get::<_, bool>(0))? {
                    return Ok(false);
                }
            }
            Ok(true)
        })
    }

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
            // Indexed miss first: missing settle-time evidence is not a lane
            // witness and does not require an ancestry walk.
            let root = tx
                .query_row(
                    "SELECT r.source_root_id FROM turn_results r
                     JOIN result_routes route ON route.result_id=r.id AND route.parent_id=r.source_parent_id
                     WHERE r.id=?3 AND r.source_parent_id=?1 AND r.worker_id=?2
                       AND r.source_root_id<>r.source_parent_id",
                    params![parent.0, child.0, delivery.0],
                    |row| row.get::<_, String>(0).map(AgentId),
                )
                .optional()?;
            Ok(root.is_some() && live_root_for_edge(tx, parent, child)? == root)
        })
    }
}

#[cfg(test)]
mod tests;
