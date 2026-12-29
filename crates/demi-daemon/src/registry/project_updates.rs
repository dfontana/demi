//! Settle-time report receipts and explicit owner cutoffs over verified reports.
//! Neither writes result routing or read/attention state.

use demi_adapters::driver::ReportWitness;
use demi_protocol::agent::{Lifecycle, ReportOutcome, Role, RunStatus};
use demi_protocol::attach::LeaseState;
use demi_protocol::authority::ProjectAuthority;
use demi_protocol::delivery::{AgentResult, RESULT_TEXT_CAP, TurnStatus};
use demi_protocol::ids::{AgentId, DeliveryId, Timestamp};
use demi_protocol::project::{
    AckUpdatesParams, LeadReply, LeadReplyHistoryItem, LeadReplyHistoryPage, ObservedUpdate,
    ProjectScope, ProjectUpdate, ProjectUpdatesParams,
};
use rusqlite::{Connection, OptionalExtension, params};

use super::authority::BRANCH;
use super::{
    DeliveryState, Registry, RequestState, Result, TxError, from_json, result_sources::live_root,
    to_json,
};

pub(super) const DDL: &str = "
CREATE TABLE IF NOT EXISTS project_report_receipts(
  result_id TEXT PRIMARY KEY NOT NULL REFERENCES turn_results(id) ON DELETE CASCADE,
  outcome TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS attach_leases_agent ON attach_leases(agent_id);
CREATE TABLE IF NOT EXISTS project_blocked_handoffs(
  lead_id TEXT PRIMARY KEY NOT NULL,
  result_id TEXT NOT NULL UNIQUE REFERENCES project_report_receipts(result_id) ON DELETE CASCADE,
  visible INTEGER NOT NULL DEFAULT 0 CHECK(visible IN (0,1)));
";

fn require_lane(c: &Connection, scope: &ProjectScope) -> std::result::Result<(), TxError> {
    if live_root(c, &scope.lead_id)?.as_ref() != Some(&scope.director_id) {
        return Err("project lead lane is unavailable".into());
    }
    Ok(())
}

fn branch_clear(c: &Connection, lead: &AgentId) -> rusqlite::Result<bool> {
    // After live handback a late child result can remain pending for the
    // owner alone. It is not incoming work for a delegated branch. Keep it
    // blocking while any protected member could still claim it via wait.
    c.prepare_cached(&format!(
        "{BRANCH}, shared_only(lead_id) AS (
             SELECT p.lead_id FROM project_authority p
             JOIN agents a ON a.id=p.lead_id AND a.parent_id=p.director_id
             WHERE p.lead_id=?1 AND p.held=0
               AND NOT EXISTS(SELECT 1 FROM branch b JOIN project_live_work w ON w.agent_id=b.id
                              WHERE w.active=1))
        SELECT EXISTS(SELECT 1 FROM branch)
           AND NOT EXISTS(SELECT 1 FROM branch b JOIN requests req ON req.agent_id=b.id
                          WHERE req.state IN (?2,?3))
           AND NOT EXISTS(SELECT 1 FROM branch b JOIN held_prompts h ON h.agent_id=b.id)
           AND NOT EXISTS(SELECT 1 FROM branch b JOIN panel_intent p ON p.agent_id=b.id)
           AND NOT EXISTS(SELECT 1 FROM branch b JOIN result_routes d ON d.parent_id=b.id
                          WHERE d.state=?4 AND NOT EXISTS(
                              SELECT 1 FROM project_private_results r
                              JOIN shared_only s ON s.lead_id=r.lead_id
                              WHERE r.result_id=d.result_id))
           AND NOT EXISTS(SELECT 1 FROM branch b JOIN agents a ON a.id=b.id
                          WHERE a.stop_intent IS NOT NULL OR a.lifecycle IN (?5,?6,?7)
                             OR (a.id<>?1 AND a.lifecycle=?8 AND a.run_status<>?9)
                             OR COALESCE((SELECT CASE WHEN payload -> '$.status.state' IN (?10,?11)
                                                     THEN 0 ELSE 1 END
                                          FROM attach_leases WHERE agent_id=b.id
                                          ORDER BY rowid DESC LIMIT 1),0))"
    ))?
    .query_row(
        params![
            lead.0,
            RequestState::Open,
            RequestState::Answering,
            DeliveryState::Pending,
            to_json(&Lifecycle::Queued),
            to_json(&Lifecycle::Starting),
            to_json(&Lifecycle::Attached),
            to_json(&Lifecycle::Running),
            to_json(&RunStatus::Idle),
            to_json(&LeaseState::Completed),
            to_json(&LeaseState::Failed),
        ],
        |r| r.get(0),
    )
}

/// Called only for a newly inserted result, before adding its delivery route.
/// Live attribution is established upstream; recheck the durable facts in the
/// same transaction. A mismatch leaves the ordinary settlement untouched.
pub(super) fn record_report(
    c: &Connection,
    id: &str,
    result: &AgentResult,
    full_text: &str,
    current_authority: Option<&ProjectAuthority>,
    witness: &ReportWitness,
) -> rusqlite::Result<()> {
    let authority = &witness.authority;
    if current_authority != Some(authority)
        || authority.lead_id != result.id
        || result.status != TurnStatus::Done
        || result.error.is_some()
        || result
            .source_message_id
            .as_deref()
            .is_none_or(|s| s.trim().is_empty())
        || ReportOutcome::parse(full_text).0 != witness.outcome
    {
        return Ok(());
    }
    // An attributed but empty final message can show Missing on the Desk.
    // The regular source-edge resolver omits blank result history: keep that
    // untouched and independently prove the direct live edge in this case.
    let blank_missing = witness.outcome == ReportOutcome::Missing && full_text.trim().is_empty();
    if blank_missing && live_root(c, &result.id)?.as_ref() != Some(&authority.director_id) {
        return Ok(());
    }
    let eligible: bool = c.query_row(
        "SELECT EXISTS(
             SELECT 1 FROM turn_results r
             JOIN agents a ON a.id=r.worker_id
             JOIN launches l ON l.agent_id=r.worker_id AND l.n=r.launch_n
             WHERE r.id=?2 AND r.worker_id=?1
               AND ((r.source_root_id=?3 AND r.source_parent_id=?3) OR ?5)
               AND a.lifecycle=?4
               AND l.n=(SELECT MAX(n) FROM launches WHERE agent_id=?1)
               AND l.exit IS NULL AND l.last_seq<r.settle_seq
               AND NOT EXISTS(SELECT 1 FROM turn_results prior WHERE prior.worker_id=?1
                   AND prior.source_message_id=r.source_message_id AND prior.id<>r.id))",
        params![
            result.id.0,
            id,
            authority.director_id.0,
            to_json(&Lifecycle::Running),
            blank_missing,
        ],
        |r| r.get(0),
    )?;
    if eligible && branch_clear(c, &result.id)? {
        c.execute(
            "INSERT INTO project_report_receipts(result_id,outcome) VALUES (?1,?2)",
            params![id, to_json(&witness.outcome)],
        )?;
        // Only a fresh verified settlement can create a candidate. Whether
        // the owner is needed depends on live routing after commit.
        if witness.outcome == ReportOutcome::Blocked {
            c.execute(
                "INSERT INTO project_blocked_handoffs(lead_id,result_id) VALUES (?1,?2)",
                params![result.id.0, id],
            )?;
        }
    }
    Ok(())
}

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
    /// Durable blockers only; the caller still owns live writer, queue and
    /// authority checks. Settlement repeats this inside the result transaction.
    pub(crate) fn report_branch_clear(&self, lead: &AgentId) -> Result<bool> {
        self.with(|c| branch_clear(c, lead))
    }

    pub(crate) fn project_updates(&self, p: ProjectUpdatesParams) -> Result<Vec<ProjectUpdate>> {
        self.with_tx(|tx| {
            require_director(tx, &p.director_id)?;
            let mut q = tx.prepare(
                "SELECT lead.id, latest.id, latest.turn, json_extract(latest.payload, '$.settledAt'), prior.id
                 FROM agents lead
                 LEFT JOIN project_update_checkpoints cp ON cp.director_id=?1 AND cp.lead_id=lead.id
                 LEFT JOIN turn_results prior ON prior.id=cp.delivery_id
                 JOIN turn_results latest ON latest.id=(
                   SELECT r.id FROM turn_results r JOIN project_report_receipts report ON report.result_id=r.id
                   WHERE r.source_root_id=?1 AND r.source_parent_id=?1 AND r.worker_id=lead.id
                     AND r.turn>COALESCE(prior.turn,0) AND report.outcome=?3 ORDER BY r.turn DESC LIMIT 1)
                 WHERE lead.parent_id=?1 AND lead.role=?2
                 ORDER BY latest.rowid DESC",
            )?;
            Ok(q.query_map(params![p.director_id.0, to_json(&Role::Worker), to_json(&ReportOutcome::Complete)], |r| {
                Ok(ProjectUpdate {
                    scope: ProjectScope { director_id: p.director_id.clone(), lead_id: AgentId(r.get(0)?) },
                    latest: DeliveryId(r.get(1)?), turn: r.get(2)?, settled_at: Timestamp(r.get::<_, i64>(3)? as u64),
                    checkpoint: r.get::<_, Option<String>>(4)?.map(DeliveryId),
                })
            })?.collect::<rusqlite::Result<_>>()?)
        })
    }

    /// One exact verified report, independent of the length of chat history or
    /// later activity. Reading it changes neither the cutoff nor chat receipts.
    pub(crate) fn project_report(&self, p: AckUpdatesParams) -> Result<LeadReplyHistoryPage> {
        let [observed] = p.observed.as_slice() else {
            return Err("supply exactly one observed report".into());
        };
        self.with_tx(|tx| {
            let scope = ProjectScope {
                director_id: p.director_id.clone(),
                lead_id: observed.lead_id.clone(),
            };
            require_lane(tx, &scope)?;
            let (mut result, full_text, seen): (AgentResult, Option<String>, bool) = tx
                .query_row(
                    "SELECT r.payload, r.full_text, attention.seen FROM turn_results r
                 JOIN project_report_receipts report ON report.result_id=r.id
                 JOIN lead_reply_attention attention ON attention.result_id=r.id
                 WHERE r.id=?1 AND r.worker_id=?2 AND r.source_root_id=?3 AND r.source_parent_id=?3
                   AND report.outcome=?4",
                    params![
                        observed.delivery_id.0,
                        observed.lead_id.0,
                        p.director_id.0,
                        to_json(&ReportOutcome::Complete)
                    ],
                    |r| Ok((from_json(&r.get::<_, String>(0)?)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?
                .ok_or("observed report is unavailable in this project")?;
            let (outcome, body) =
                ReportOutcome::parse(full_text.as_deref().unwrap_or(&result.text));
            if outcome != ReportOutcome::Complete {
                return Err("verified report text is unavailable".into());
            }
            result.truncated = body.len() > RESULT_TEXT_CAP;
            result.text = body[..body.floor_char_boundary(RESULT_TEXT_CAP)].to_owned();
            Ok(LeadReplyHistoryPage {
                replies: vec![LeadReplyHistoryItem {
                    seen,
                    reply: LeadReply {
                        id: observed.delivery_id.clone(),
                        result,
                    },
                }],
                older_before: None,
            })
        })
    }

    pub(crate) fn acknowledge_updates(
        &self,
        p: AckUpdatesParams,
    ) -> std::result::Result<Vec<ObservedUpdate>, TxError> {
        // Keep the existing wire envelope but reject old bulk controls, even
        // when every member independently identifies a valid finished report.
        let [row] = p.observed.as_slice() else {
            return Err("supply exactly one observed report".into());
        };
        self.transaction(|tx| {
            let scope = ProjectScope {
                director_id: p.director_id.clone(),
                lead_id: row.lead_id.clone(),
            };
            require_lane(tx, &scope)?;
            let turn = tx.query_row(
                "SELECT r.turn FROM turn_results r JOIN project_report_receipts report ON report.result_id=r.id
                 WHERE r.id=?1 AND r.worker_id=?2 AND r.source_root_id=?3 AND r.source_parent_id=?3
                   AND report.outcome=?4",
                params![row.delivery_id.0, row.lead_id.0, p.director_id.0, to_json(&ReportOutcome::Complete)], |r| r.get::<_, u32>(0),
            ).optional()?.ok_or("observed report is unavailable in this project")?;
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
            Ok(vec![ObservedUpdate { lead_id: row.lead_id.clone(), delivery_id }])
        })
    }
}

#[cfg(test)]
pub(super) mod tests;
