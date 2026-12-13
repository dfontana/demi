//! Explicit owner progress cutoffs over canonical direct-lead settlements.
//! Never writes result routing or read/attention state.

use std::collections::HashSet;

use demi_protocol::agent::Role;
use demi_protocol::ids::{AgentId, DeliveryId, Timestamp};
use demi_protocol::topics::*;
use rusqlite::{Connection, OptionalExtension, params};

use super::{Registry, Result, TxError, to_json, topics::require_lane};

fn require_director(c: &Connection, director: &AgentId) -> std::result::Result<(), TxError> {
    let live: bool = c.query_row(
        "SELECT EXISTS(SELECT 1 FROM agents WHERE id=?1 AND role=?2 AND parent_id IS NULL)",
        params![director.0, to_json(&Role::Director)],
        |r| r.get(0),
    )?;
    if !live {
        return Err("project director is unavailable".into());
    }
    Ok(())
}

impl Registry {
    pub(crate) fn project_updates(&self, p: ProjectUpdatesParams) -> Result<Vec<ProjectUpdate>> {
        self.with_tx(|tx| {
            require_director(tx, &p.director_id)?;
            let mut q = tx.prepare(
                "SELECT lead.id, latest.id, latest.turn, json_extract(latest.payload, '$.settledAt'), prior.id
                 FROM agents lead JOIN turn_results latest ON latest.id=(
                   SELECT r.id FROM turn_results r WHERE r.source_root_id=?1 AND r.source_parent_id=?1
                    AND r.worker_id=lead.id ORDER BY r.turn DESC LIMIT 1)
                 LEFT JOIN project_update_checkpoints cp ON cp.director_id=?1 AND cp.lead_id=lead.id
                 LEFT JOIN turn_results prior ON prior.id=cp.delivery_id
                 WHERE lead.parent_id=?1 AND lead.role=?2 AND latest.turn>COALESCE(prior.turn,0)
                 ORDER BY latest.rowid DESC",
            )?;
            Ok(q.query_map(params![p.director_id.0, to_json(&Role::Worker)], |r| {
                Ok(ProjectUpdate {
                    scope: TopicScope { director_id: p.director_id.clone(), lead_id: AgentId(r.get(0)?) },
                    latest: DeliveryId(r.get(1)?), turn: r.get(2)?, settled_at: Timestamp(r.get::<_, i64>(3)? as u64),
                    checkpoint: r.get::<_, Option<String>>(4)?.map(DeliveryId),
                })
            })?.collect::<rusqlite::Result<_>>()?)
        })
    }

    pub(crate) fn acknowledge_updates(&self, p: AckUpdatesParams) -> Result<Vec<ObservedUpdate>> {
        if p.observed.len() > MAX_UPDATE_ACK_BATCH {
            return Err(format!(
                "at most {MAX_UPDATE_ACK_BATCH} update cutoffs may be acknowledged at once"
            ));
        }
        let mut unique = HashSet::new();
        if !p.observed.iter().all(|r| unique.insert(&r.lead_id)) {
            return Err("supply one observed cutoff per project".into());
        }
        self.with_tx(|tx| {
            require_director(tx, &p.director_id)?;
            p.observed.into_iter().map(|row| {
                let scope = TopicScope { director_id: p.director_id.clone(), lead_id: row.lead_id.clone() };
                require_lane(tx, &scope)?;
                let turn: u32 = tx.query_row(
                    "SELECT turn FROM turn_results WHERE id=?1 AND worker_id=?2
                     AND source_root_id=?3 AND source_parent_id=?3",
                    params![row.delivery_id.0, row.lead_id.0, p.director_id.0], |r| r.get(0),
                ).optional()?.ok_or("observed update is unavailable in this project")?;
                tx.execute(
                    "INSERT INTO project_update_checkpoints(director_id,lead_id,delivery_id) VALUES (?1,?2,?3)
                     ON CONFLICT(director_id,lead_id) DO UPDATE SET delivery_id=excluded.delivery_id
                     WHERE (SELECT turn FROM turn_results WHERE id=project_update_checkpoints.delivery_id) < ?4",
                    params![p.director_id.0, row.lead_id.0, row.delivery_id.0, turn],
                )?;
                let delivery_id = tx.query_row(
                    "SELECT delivery_id FROM project_update_checkpoints WHERE director_id=?1 AND lead_id=?2",
                    params![p.director_id.0, row.lead_id.0], |r| r.get::<_, String>(0).map(DeliveryId),
                )?;
                Ok(ObservedUpdate { lead_id: row.lead_id, delivery_id })
            }).collect()
        })
    }
}

#[cfg(test)]
mod tests;
