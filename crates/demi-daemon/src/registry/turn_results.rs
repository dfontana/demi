//! Settled turn facts and their independently consumed delivery routes.

use demi_protocol::agent::SettledTurnSummary;
use demi_protocol::authority::ProjectHandler;
use demi_protocol::delivery::{AgentResult, Delivery, RESULT_TEXT_CAP};

use super::{
    AgentId, AgentRecord, DeliveryId, DeliveryState, OptionalExtension, Registry, RequestState,
    Result, RouteState, Timestamp, from_json, opt_json, params, project_updates, result_sources,
    to_json,
};

pub(super) const DDL: &str = "
CREATE TABLE IF NOT EXISTS turn_results(
  id TEXT PRIMARY KEY NOT NULL,
  launch_n INTEGER NOT NULL, settle_seq INTEGER NOT NULL,
  -- Project identity once on insert so edges, badges and routes can
  -- select the relevant rows without first parsing result payloads.
  worker_id TEXT GENERATED ALWAYS AS (json_extract(payload, '$.id')) STORED NOT NULL,
  turn INTEGER GENERATED ALWAYS AS (json_extract(payload, '$.turn')) STORED NOT NULL,
  source_message_id TEXT GENERATED ALWAYS AS (json_extract(payload, '$.sourceMessageId')) STORED,
  source_root_id TEXT, source_parent_id TEXT,
  payload TEXT NOT NULL, full_text TEXT,
  CHECK((source_root_id IS NULL) = (source_parent_id IS NULL)),
  UNIQUE(worker_id, turn), UNIQUE(worker_id, launch_n, settle_seq));
CREATE INDEX IF NOT EXISTS turn_results_lane ON turn_results(source_root_id, worker_id, turn)
  WHERE source_root_id=source_parent_id;
CREATE INDEX IF NOT EXISTS turn_results_source ON turn_results(worker_id, source_message_id)
  WHERE source_message_id IS NOT NULL;
CREATE TABLE IF NOT EXISTS result_routes(
  result_id TEXT PRIMARY KEY NOT NULL REFERENCES turn_results(id) ON DELETE CASCADE,
  parent_id TEXT, state TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS result_routes_wait ON result_routes(state);
CREATE INDEX IF NOT EXISTS result_routes_push ON result_routes(state, parent_id)
  WHERE parent_id IS NOT NULL;
";

pub(crate) enum RoutePlan {
    Wait,
    Push,
}

pub(crate) struct PendingResultRoute {
    pub id: DeliveryId,
    pub parent: Option<AgentId>,
    pub worker: AgentId,
    pub private_lead: Option<AgentId>,
}

/// The same sequence advances new results and invalidates chat links.
/// Even a failed turn or one from an older lane can reuse an assistant ID.
pub(super) fn settled_through(c: &rusqlite::Connection, worker: &AgentId) -> rusqlite::Result<u32> {
    c.query_row(
        "SELECT COALESCE(MAX(turn), 0) FROM turn_results WHERE worker_id=?1",
        [&worker.0],
        |r| r.get(0),
    )
}

const SELECTED_DELIVERIES: &str = "
    SELECT r.id, route.parent_id, r.payload, selected.key FROM json_each(?1) selected
    CROSS JOIN result_routes route ON route.result_id=selected.value
    CROSS JOIN turn_results r ON r.id=route.result_id
    WHERE route.state=?2 AND (?3 IS NULL OR route.parent_id=?3)";

fn decode_delivery(r: &rusqlite::Row<'_>) -> rusqlite::Result<Delivery> {
    let a: AgentResult = from_json(&r.get::<_, String>(2)?)?;
    Ok(Delivery {
        id: DeliveryId(r.get(0)?),
        parent_id: r.get::<_, Option<String>>(1)?.map(AgentId),
        worker_id: a.id,
        worker_name: a.name,
        turn: a.turn,
        status: a.status,
        text: a.text,
        truncated: a.truncated,
        error: a.error,
        usage: a.usage,
        owner_prompt: a.owner_prompt,
        settled_at: a.settled_at,
    })
}

impl Registry {
    /// Idempotent even if demid dies before advancing last_seq. Old replay
    /// records never call this, so upgrading does not replay historical results.
    #[cfg(test)]
    pub fn settle(
        &self,
        a: &AgentRecord,
        launch: u32,
        seq: u64,
        at: Timestamp,
        s: demi_adapters::driver::Settlement,
        owner_prompt: Option<String>,
    ) -> Result<()> {
        self.settle_with_topic(a, launch, seq, at, s, owner_prompt, None)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn settle_with_topic(
        &self,
        a: &AgentRecord,
        launch: u32,
        seq: u64,
        at: Timestamp,
        s: demi_adapters::driver::Settlement,
        owner_prompt: Option<String>,
        topic: Option<&demi_adapters::driver::TopicReplyWitness>,
    ) -> Result<()> {
        self.with_tx(|tx| {
            let turn = settled_through(tx, &a.id)?
                .checked_add(1)
                .ok_or("settled turn limit reached")?;
            let truncated = s.text.len() > RESULT_TEXT_CAP;
            let text = if truncated {
                s.text[..s.text.floor_char_boundary(RESULT_TEXT_CAP)].to_owned()
            } else {
                s.text.clone()
            };
            let result = AgentResult {
                source_message_id: s.source_message_id,
                id: a.id.clone(),
                name: a.name.clone(),
                turn,
                status: s.status,
                text,
                truncated,
                error: s.error,
                usage: s.usage,
                session: Some(a.session_ref.clone()),
                owner_prompt,
                settled_at: at,
            };
            let id = format!("{}/{launch}/{seq}", a.id);
            let edge = result_sources::resolve(tx, a.parent_id.as_ref(), &result, &s.text)?;
            let inserted = tx.execute(
                "INSERT INTO turn_results(id,launch_n,settle_seq,payload,full_text,source_root_id,source_parent_id)
                 VALUES (?1,?2,?3,?4,?5,?6,?7) ON CONFLICT(id) DO NOTHING",
                params![
                    id,
                    launch,
                    seq as i64,
                    to_json(&result),
                    truncated.then_some(&s.text),
                    edge.as_ref().map(|e| &e.root.0),
                    edge.as_ref().map(|e| &e.parent.0),
                ],
            )?;
            if inserted == 1 {
                // Even an unverified or failed new turn supersedes the old
                // blocker. Replaying a settlement never clears a newer one.
                super::handoffs::supersede(tx, &a.id)?;
                // The writer can settle after Hand back. Freeze privacy from
                // the branch's handler OR this member's protected live work,
                // in the same transaction as the immutable result.
                let authority = super::authority::authority_on(tx, &a.id)
                    .map_err(super::TxError::Refused)?;
                if let Some(witness) = &s.report {
                    project_updates::record_report(tx, &id, &result, &s.text, authority.as_ref(), witness)?;
                }
                let private = match authority {
                    Some(project) if project.handler == ProjectHandler::Owner => Some(project),
                    Some(project) if tx.query_row(
                        "SELECT EXISTS(SELECT 1 FROM project_live_work
                         WHERE agent_id=?1 AND lead_id=?2 AND active=1)",
                        params![a.id.0, project.lead_id.0],
                        |r| r.get::<_, bool>(0),
                    )? => Some(project),
                    _ => None,
                };
                if let Some(authority) = &private {
                    tx.execute("INSERT INTO project_private_results(result_id,lead_id) VALUES (?1,?2)", params![id,authority.lead_id.0])?;
                }
                // A direct lead's settlement is still available to owner
                // wait. It has no push destination, even after handback or
                // director replacement. The private marker still gates waits.
                let recipient = if private.is_some_and(|p| p.lead_id == a.id) {
                    None
                } else {
                    a.parent_id.as_ref().map(|p| &p.0)
                };
                tx.execute(
                    "INSERT INTO result_routes(result_id,parent_id,state) VALUES (?1,?2,?3)",
                    params![id, recipient, DeliveryState::Pending],
                )?;
                if let Some(witness) = topic {
                    super::topics::record_reply(tx, witness, &result, launch, &id)?;
                }
                if edge.is_some_and(|e| e.root == e.parent) {
                    tx.execute("INSERT INTO lead_reply_attention(result_id) VALUES (?1)", [id])?;
                }
            }
            Ok(())
        })
    }

    /// Owner row metadata only. The worker/turn index selects one record;
    /// extract its status without decoding or returning the result body.
    pub(crate) fn last_settled_turn(&self, id: &AgentId) -> Result<Option<SettledTurnSummary>> {
        self.with(|c| {
            c.prepare_cached(
                "SELECT result.turn, result.payload -> '$.status', report.outcome FROM turn_results result
                 LEFT JOIN project_report_receipts report ON report.result_id=result.id
                 WHERE result.worker_id=?1 ORDER BY result.turn DESC LIMIT 1",
            )?
            .query_row([&id.0], |row| {
                Ok(SettledTurnSummary {
                    turn: row.get(0)?,
                    status: from_json(&row.get::<_, String>(1)?)?,
                    report_outcome: opt_json(row.get(2)?)?,
                })
            })
            .optional()
        })
    }

    pub fn result(&self, id: &AgentId, full: bool) -> Result<Option<AgentResult>> {
        self.result_visible(id, full, None)
    }

    pub(crate) fn result_visible(
        &self,
        id: &AgentId,
        full: bool,
        caller: Option<&AgentId>,
    ) -> Result<Option<AgentResult>> {
        self.with(|c| {
            c.query_row(
                "SELECT result.payload, result.full_text, private.lead_id FROM turn_results result
                 LEFT JOIN project_private_results private ON private.result_id=result.id
                 WHERE result.worker_id=?1 AND (?2 IS NULL OR result.launch_n>?2)
                 ORDER BY result.turn DESC LIMIT 1",
                params![id.0, super::conversations::archived_through(c, id)?],
                |r| {
                    if let Some(caller) = caller
                        && let Some(lead) = r.get::<_, Option<String>>(2)?.map(AgentId)
                        && !super::live::accepts_private_on(c, caller, &lead)?
                    {
                        return Ok(None);
                    }
                    let mut result: AgentResult = from_json(&r.get::<_, String>(0)?)?;
                    if full && let Some(full_text) = r.get(1)? {
                        result.text = full_text;
                        result.truncated = false;
                    }
                    Ok(Some(result))
                },
            )
            .optional()
            .map(Option::flatten)
        })
    }

    /// Plan without loading payloads. Waits include parentless routes and
    /// use global arrival order; pushes use the addressed index and keep FIFO
    /// order within each recipient.
    pub(crate) fn pending_result_routes(&self, plan: RoutePlan) -> Result<Vec<PendingResultRoute>> {
        let order = match plan {
            RoutePlan::Push => {
                "AND route.parent_id IS NOT NULL ORDER BY route.parent_id, route.rowid"
            }
            RoutePlan::Wait => "ORDER BY route.rowid",
        };
        self.with(|c| {
            let mut st = c.prepare_cached(&format!(
                "SELECT route.result_id, route.parent_id, r.worker_id, private.lead_id
                 FROM result_routes route
                 JOIN turn_results r ON r.id=route.result_id
                 LEFT JOIN project_private_results private ON private.result_id=route.result_id
                 WHERE route.state=?1 {order}"
            ))?;
            st.query_map([DeliveryState::Pending], |r| {
                Ok(PendingResultRoute {
                    id: DeliveryId(r.get(0)?),
                    parent: r.get::<_, Option<String>>(1)?.map(AgentId),
                    worker: AgentId(r.get(2)?),
                    private_lead: r.get::<_, Option<String>>(3)?.map(AgentId),
                })
            })?
            .collect()
        })
    }

    /// Only load selected IDs, in the supplied order. Recheck that each row
    /// is still pending and, for a push, still addressed to the same parent.
    pub(crate) fn load_pending_deliveries(
        &self,
        ids: &[DeliveryId],
        parent: Option<&AgentId>,
    ) -> Result<Vec<Delivery>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        // One batch lookup with no variable-count limit. Drive primary-key
        // lookups from the ID array rather than rescanning all pending rows.
        let mut slots = vec![None; ids.len()];
        let ids = to_json(&ids);
        self.with(|c| {
            let mut st = c.prepare_cached(SELECTED_DELIVERIES)?;
            let mut rows =
                st.query(params![ids, DeliveryState::Pending, parent.map(|id| &id.0)])?;
            while let Some(row) = rows.next()? {
                // json_each.key is the input array offset. An SQL ORDER BY
                // here can spill entire result bodies to disk under the lock.
                slots[row.get::<_, u32>(3)? as usize] = Some(decode_delivery(row)?);
            }
            Ok(())
        })?;
        Ok(slots.into_iter().flatten().collect())
    }

    #[cfg(test)]
    pub fn pending_deliveries(&self) -> Result<Vec<Delivery>> {
        let ids = self
            .pending_result_routes(RoutePlan::Wait)?
            .into_iter()
            .map(|route| route.id)
            .collect::<Vec<_>>();
        self.load_pending_deliveries(&ids, None)
    }

    /// Pending recipient pushes block idle parking, including reserved but
    /// unacknowledged batches. Rows that only the owner or a protected native
    /// wait can claim must not keep a delegated writer awake.
    pub fn has_pending_delivery(&self, recipient: &AgentId) -> Result<bool> {
        self.with_tx(|c| {
            let authority = super::authority::authority_on(c, recipient)
                .map_err(super::TxError::Refused)?;
            if authority.as_ref().is_some_and(|project| project.handler == ProjectHandler::Director)
                && c.query_row(
                    "SELECT EXISTS(SELECT 1 FROM project_live_work WHERE agent_id=?1 AND active=1)",
                    [&recipient.0],
                    |r| r.get::<_, bool>(0),
                )?
            {
                return Ok(false);
            }
            let private_push_lead = authority
                .filter(|project| project.handler == ProjectHandler::Owner)
                .map(|project| project.lead_id.0);
            Ok(c.query_row(
                "SELECT EXISTS(SELECT 1 FROM result_routes route
                               LEFT JOIN project_private_results private ON private.result_id=route.result_id
                               WHERE route.state=?1 AND route.parent_id=?2
                                 AND (private.lead_id IS NULL OR private.lead_id=?5))
                     OR EXISTS(SELECT 1 FROM request_routes route
                               JOIN requests req ON req.id = route.request_id
                               JOIN agents worker ON worker.id = req.agent_id
                               LEFT JOIN project_private_requests private ON private.request_id=route.request_id
                               WHERE route.state = ?3 AND req.state = ?4 AND worker.parent_id = ?2
                                 AND (private.lead_id IS NULL OR private.lead_id=?5))",
                params![
                    DeliveryState::Pending,
                    recipient.0,
                    RouteState::Pending,
                    RequestState::Open,
                    private_push_lead,
                ],
                |r| r.get(0),
            )?)
        })
    }

    pub fn delivery_state(&self, ids: &[DeliveryId], state: DeliveryState) -> Result<()> {
        self.with(|c| {
            let tx = c.unchecked_transaction()?;
            for id in ids {
                tx.execute(
                    "UPDATE result_routes SET state=?1 WHERE result_id=?2 AND state=?3",
                    params![state, id.0, DeliveryState::Pending],
                )?;
            }
            tx.commit()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::test_support::{record, settle, temp_registry};
    use demi_protocol::delivery::TurnStatus;

    #[test]
    fn selected_batch_keeps_input_order_and_skips_stale_routes_without_sorting_bodies() {
        let (_dir, reg) = temp_registry();
        let parent = record("parent".into());
        reg.insert_agent(&parent).unwrap();
        let mut worker = record("worker".into());
        worker.parent_id = Some(parent.id.clone());
        worker.spec.parent_id = worker.parent_id.clone();
        reg.insert_agent(&worker).unwrap();
        for n in 1..=12 {
            settle(&reg, &worker, n, TurnStatus::Done, "result");
        }
        let mut ids = reg
            .pending_result_routes(RoutePlan::Push)
            .unwrap()
            .into_iter()
            .map(|route| route.id)
            .collect::<Vec<_>>();
        ids.reverse();
        reg.delivery_state(&ids[1..2], DeliveryState::Claimed)
            .unwrap();
        reg.with(|c| {
            c.execute(
                "UPDATE result_routes SET parent_id='other' WHERE result_id=?1",
                [&ids[3].0],
            )?;
            let mut st = c.prepare(SELECTED_DELIVERIES)?;
            let mut rows = st.query(params![to_json(&ids), DeliveryState::Pending, parent.id.0])?;
            while rows.next()?.is_some() {}
            drop(rows);
            assert_eq!(st.get_status(rusqlite::StatementStatus::Sort), 0);
            Ok(())
        })
        .unwrap();
        let turns = |destination| {
            reg.load_pending_deliveries(&ids, destination)
                .unwrap()
                .into_iter()
                .map(|delivery| delivery.turn)
                .collect::<Vec<_>>()
        };
        assert_eq!(turns(Some(&parent.id)), [12, 10, 8, 7, 6, 5, 4, 3, 2, 1]);
        assert_eq!(turns(None), [12, 10, 9, 8, 7, 6, 5, 4, 3, 2, 1]);
    }
}
