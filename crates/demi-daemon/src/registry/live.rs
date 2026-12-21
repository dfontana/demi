//! The handler governs *new* work; a writer finishing owner-held work retains
//! the narrower audience until the actor proves its own input boundary. A row
//! is not a replay intent. Inactive rows still identify protected history.

use demi_protocol::authority::{ProjectAuthority, ProjectHandler};
use demi_protocol::ids::{AgentId, RequestId};
use demi_protocol::interaction::InteractionRequest;
use rusqlite::{Connection, OptionalExtension, params};

use super::{AgentRecord, Registry, RequestState, authority, live_schema};
use crate::util::Result;

#[cfg(test)]
mod tests;

pub(super) fn protect_on(
    c: &Connection,
    project: &ProjectAuthority,
    members: &[AgentId],
) -> rusqlite::Result<()> {
    // Decide all open requests in the very transaction that changes the
    // handler. An open arriving later sees the actor marker in tag_request.
    let lead = &project.lead_id.0;
    let decisions = c.execute(
        &format!("{} INSERT OR IGNORE INTO project_private_requests(request_id,lead_id)
                  SELECT r.id,?1 FROM requests r JOIN branch b ON b.id=r.agent_id WHERE r.state IN (?2,?3)",authority::BRANCH),
        params![lead,RequestState::Open,RequestState::Answering],
    )?;
    // A stopped, interrupted or failed writer can leave a partial transcript
    // and stderr without a settled result. Retain the history without treating
    // it as live work or requiring a Resume to finish the handback.
    let history = c.execute(
        &format!(
            "{} INSERT OR IGNORE INTO project_live_work(agent_id,lead_id,revision,active)
                  SELECT a.id,?1,?2,0 FROM agents a JOIN branch b ON b.id=a.id
                  WHERE json_extract(a.lifecycle,'$.state') IN ('interrupted','failed','stopped')",
            authority::BRANCH
        ),
        params![lead, project.revision as i64],
    )?;
    if members.is_empty() && decisions == 0 && history == 0 {
        return Ok(());
    }
    live_schema::activate(c)?;
    for id in members {
        c.execute(
            "INSERT INTO project_live_work(agent_id,lead_id,revision,active) VALUES (?1,?2,?3,1)
             ON CONFLICT(agent_id) DO UPDATE SET revision=excluded.revision,active=1",
            params![id.0, lead, project.revision as i64],
        )?;
    }
    Ok(())
}

/// Interactive turns hydrate history without settling a result. Fence those
/// bytes when the lease ends, before Hand back can admit a new reader. This
/// is history only: never start or clear any ongoing protected work.
pub(super) fn protect_attach_history(
    c: &Connection,
    id: &AgentId,
    lease_id: &str,
) -> std::result::Result<(), super::TxError> {
    use demi_protocol::attach::LeaseState;

    if let Some(project) = authority::authority_on(c, id).map_err(super::TxError::Refused)?
        && project.handler == ProjectHandler::Owner
        // A canceled Releasing intent never gave the interactive writer a lease.
        && !c.query_row(
            "SELECT EXISTS(SELECT 1 FROM attach_leases WHERE agent_id=?1 AND lease_id=?2
                           AND payload -> '$.status.state'=?3)",
            params![id.0, lease_id, super::to_json(&LeaseState::Releasing)],
            |r| r.get::<_, bool>(0),
        )?
        && c.execute(
            "INSERT OR IGNORE INTO project_live_work(agent_id,lead_id,revision,active)
             VALUES (?1,?2,?3,0)",
            params![id.0, project.lead_id.0, project.revision as i64],
        )? == 1
    {
        live_schema::activate(c)?;
    }
    Ok(())
}

/// Dispatch from a protected actor cannot launder a child into a new audience,
/// even if launch is delayed for capacity.
pub(super) fn inherit_work(c: &Connection, a: &AgentRecord) -> rusqlite::Result<()> {
    if let Some(parent) = &a.parent_id {
        c.execute(
            "INSERT INTO project_live_work(agent_id,lead_id,revision,active)
             SELECT ?1,lead_id,revision,1 FROM project_live_work WHERE agent_id=?2 AND active=1",
            params![a.id.0, parent.0],
        )?;
    }
    Ok(())
}

pub(super) fn tag_request(c: &Connection, req: &InteractionRequest) -> rusqlite::Result<()> {
    c.execute(
        "INSERT OR IGNORE INTO project_private_requests(request_id,lead_id)
         SELECT ?1,lead_id FROM project_live_work WHERE agent_id=?2 AND active=1",
        params![req.id.0, req.agent_id.0],
    )?;
    Ok(())
}

pub(super) fn accepts_private_on(
    c: &Connection,
    member: &AgentId,
    lead: &AgentId,
) -> rusqlite::Result<bool> {
    let Some(a) = authority::authority_on(c, member)
        .map_err(|e| rusqlite::Error::ToSqlConversionFailure(e.into()))?
    else {
        return Ok(false);
    };
    if a.lead_id != *lead {
        return Ok(false);
    }
    if a.handler == ProjectHandler::Owner {
        return Ok(true);
    }
    c.query_row("SELECT EXISTS(SELECT 1 FROM project_live_work WHERE agent_id=?1 AND lead_id=?2 AND active=1)",
        params![member.0,lead.0], |r| r.get(0))
}

impl Registry {
    pub(crate) fn protected_work(&self, id: &AgentId) -> Result<bool> {
        self.with(|c| {
            c.query_row(
                "SELECT EXISTS(SELECT 1 FROM project_live_work WHERE agent_id=?1 AND active=1)",
                [&id.0],
                |r| r.get(0),
            )
        })
    }

    pub(crate) fn accepts_private(&self, member: &AgentId, lead: &AgentId) -> Result<bool> {
        self.with(|c| accepts_private_on(c, member, lead))
    }

    pub(crate) fn target_decision_pending(&self, id: &AgentId) -> Result<bool> {
        self.with(|c| {
            c.query_row(
                "SELECT EXISTS(SELECT 1 FROM requests WHERE agent_id=?1 AND state IN (?2,?3))",
                params![id.0, RequestState::Open, RequestState::Answering],
                |r| r.get(0),
            )
        })
    }

    pub(crate) fn private_request(&self, id: &RequestId) -> Result<Option<AgentId>> {
        self.with(|c| {
            c.query_row(
                "SELECT lead_id FROM project_private_requests WHERE request_id=?1",
                [&id.0],
                |r| r.get(0).map(AgentId),
            )
            .optional()
        })
    }

    /// Reusing a writer for new delegated work does not grant raw history
    /// access. A page can interleave old and new messages; don't guess cuts.
    /// A file opening can leave its caption and paths in a journal without
    /// a settlement, even on clean exit. Launch precedes journal creation;
    /// after that, neither today's lifecycle nor an earlier held recovery
    /// proves the history stayed empty. Even a refused launch can therefore
    /// withhold raw history, never active work or later public results.
    pub(crate) fn protected_history(&self, id: &AgentId) -> Result<bool> {
        self.with(|c| c.query_row(
            "SELECT EXISTS(SELECT 1 FROM project_live_work WHERE agent_id=?1)
             OR EXISTS(SELECT 1 FROM turn_results r JOIN project_private_results p ON p.result_id=r.id WHERE r.worker_id=?1)
             OR EXISTS(SELECT 1 FROM requests r JOIN project_private_requests p ON p.request_id=r.id WHERE r.agent_id=?1)
             OR EXISTS(SELECT 1 FROM lightweight_leads l JOIN lightweight_creates c USING(lead_id)
                       WHERE l.lead_id=?1 AND c.intent_digest GLOB 'files:*'
                         AND EXISTS(SELECT 1 FROM launches WHERE agent_id=?1))",
            [&id.0],|r|r.get(0)))
    }

    /// The actor calls this only at its own verified clean boundary. Don't let
    /// a delayed sample race the transfer's writer snapshot.
    pub(crate) fn finish_protected_work(
        &self,
        id: &AgentId,
        recheck: &std::sync::Arc<tokio::sync::Notify>,
    ) -> Result<bool> {
        self.coordination.at_actor_boundary(id, recheck, || {
            self.with(|c| {
                let a = c.query_row(
                    "SELECT * FROM agents WHERE id=?1",
                    [&id.0],
                    AgentRecord::from_row,
                )?;
                let lease:Option<crate::attach::Lease> = c.query_row(
                "SELECT payload FROM attach_leases WHERE agent_id=?1 ORDER BY rowid DESC LIMIT 1",
                [&id.0], |r|super::from_json(&r.get::<_,String>(0)?),
            ).optional()?;
                use demi_protocol::agent::Lifecycle;
                if matches!(
                    a.lifecycle,
                    Lifecycle::Queued | Lifecycle::Starting | Lifecycle::Attached
                ) || a.stop_intent.is_some()
                    || lease.is_some_and(|l| l.active())
                    // Canceling a private capacity launch can leave its task
                    // in the spawn spec. Send would rederive it on launch #1.
                    || a.spec.task.is_some() && !c.query_row(
                        "SELECT EXISTS(SELECT 1 FROM launches WHERE agent_id=?1)",
                        [&id.0], |r| r.get::<_,bool>(0),
                    )?
                {
                    return Ok(false);
                }
                c.execute(
                    "UPDATE project_live_work SET active=0 WHERE agent_id=?1 AND active=1
                 AND NOT EXISTS(SELECT 1 FROM held_prompts WHERE agent_id=?1)
                 AND NOT EXISTS(SELECT 1 FROM requests WHERE agent_id=?1 AND state IN (?2,?3))",
                    params![id.0, RequestState::Open, RequestState::Answering],
                )
                .map(|n| n == 1)
            })
        })
    }
}
