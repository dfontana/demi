//! Durable authority epochs, idempotency receipts, and a one-attempt return note.

use std::collections::HashSet;

use demi_protocol::authority::{
    ConfirmedOutcome, HandbackParams, ProjectAuthority, ProjectAuthorityResult, ProjectHandler,
    ReturnNoteStatus, TakeParams, TransferDisposition, TransferReceipt,
};
use demi_protocol::ids::{AgentId, RequestId};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use sha2::{Digest, Sha256};

use super::{AgentRecord, DeliveryState, Registry, RequestState, TxError, from_json, to_json};
use crate::util::Result;

pub(super) const SCHEMA_VERSION: &str = "3";

pub(super) const DDL: &str = "
CREATE TABLE IF NOT EXISTS project_authority(
  lead_id TEXT PRIMARY KEY NOT NULL,
  director_id TEXT NOT NULL,
  revision INTEGER NOT NULL CHECK (revision > 0),
  held INTEGER NOT NULL CHECK (held IN (0,1)),
  outcome TEXT);
CREATE TABLE IF NOT EXISTS project_transfers(
  operation_id TEXT PRIMARY KEY NOT NULL,
  lead_id TEXT NOT NULL,
  intent_digest TEXT NOT NULL,
  receipt TEXT NOT NULL,
  director_id TEXT NOT NULL,
  note TEXT,
  note_state TEXT CHECK (note_state IN ('queued','attempting','acknowledged','unconfirmed')));
CREATE INDEX IF NOT EXISTS project_transfers_lead ON project_transfers(lead_id);
CREATE INDEX IF NOT EXISTS project_return_outbox ON project_transfers(note_state, director_id)
  WHERE note_state IN ('queued','attempting');
CREATE TABLE IF NOT EXISTS project_answer_notes(
  operation_id TEXT PRIMARY KEY NOT NULL, lead_id TEXT NOT NULL, director_id TEXT NOT NULL,
  revision INTEGER NOT NULL, note TEXT, note_state TEXT NOT NULL
    CHECK (note_state IN ('queued','attempting','acknowledged','unconfirmed')));
CREATE INDEX IF NOT EXISTS project_answer_outbox ON project_answer_notes(note_state)
  WHERE note_state='queued';
CREATE TABLE IF NOT EXISTS project_bridge_offers(
  token TEXT NOT NULL, lead_id TEXT NOT NULL, lease_id TEXT NOT NULL,
  PRIMARY KEY(token,lead_id));
CREATE INDEX IF NOT EXISTS project_bridge_offer_fence ON project_bridge_offers(lease_id,lead_id);
CREATE TABLE IF NOT EXISTS project_private_results(
  result_id TEXT PRIMARY KEY NOT NULL REFERENCES turn_results(id) ON DELETE CASCADE,
  lead_id TEXT NOT NULL);
";

/// Walk registered parent edges. Depth, workspace, name, role prompt, and
/// caller-supplied placement are never proof of a lead edge.
pub(super) fn authority_on(c: &Connection, member: &AgentId) -> Result<Option<ProjectAuthority>> {
    let mut current = member.clone();
    let mut seen = HashSet::new();
    let mut child = None;
    loop {
        if !seen.insert(current.clone()) {
            return Err("cyclic project ancestry".into());
        }
        let rec = c
            .query_row(
                "SELECT * FROM agents WHERE id=?1",
                [&current.0],
                AgentRecord::from_row,
            )
            .optional()
            .map_err(sql)?;
        let Some(rec) = rec else {
            // A reaped/missing edge cannot grant delegated authority. Ordinary
            // existence and tree scopes separately handle absent rows.
            if current != *member {
                return Err("missing project ancestry".into());
            }
            return Ok(None);
        };
        if let Some(parent) = rec.parent_id {
            child = Some(current);
            current = parent;
        } else {
            if rec.role != demi_protocol::agent::Role::Director || rec.depth != 0 {
                return Ok(None);
            }
            let Some(lead_id) = child else {
                return Ok(None);
            };
            let stored: Option<(String, i64, bool)> = c
                .query_row(
                    "SELECT director_id,revision,held FROM project_authority WHERE lead_id=?1",
                    [&lead_id.0],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()
                .map_err(sql)?;
            let (revision, handler) = match stored {
                None => (0, ProjectHandler::Director),
                Some((id, revision, held)) if id == current.0 && revision > 0 => (
                    revision as u64,
                    if held {
                        ProjectHandler::Owner
                    } else {
                        ProjectHandler::Director
                    },
                ),
                Some(_) => {
                    return Err("project authority disagrees with registered director".into());
                }
            };
            return Ok(Some(ProjectAuthority {
                lead_id,
                director_id: current,
                revision,
                handler,
            }));
        }
    }
}

fn sql(e: rusqlite::Error) -> String {
    e.to_string()
}

fn receipt_on(
    c: &Connection,
    operation: &str,
) -> rusqlite::Result<Option<(String, TransferReceipt)>> {
    c.query_row(
        "SELECT intent_digest, receipt, note_state FROM project_transfers WHERE operation_id=?1",
        [operation],
        |r| {
            let mut receipt: TransferReceipt = from_json(&r.get::<_, String>(1)?)?;
            receipt.note_status = match r.get::<_, Option<String>>(2)?.as_deref() {
                Some("queued" | "attempting") => Some(ReturnNoteStatus::Queued),
                Some("acknowledged") => Some(ReturnNoteStatus::Acknowledged),
                Some(_) => Some(ReturnNoteStatus::Unconfirmed),
                None => None,
            };
            Ok((r.get(0)?, receipt))
        },
    )
    .optional()
}

fn outcome_on(c: &Connection, lead: &AgentId) -> rusqlite::Result<Option<ConfirmedOutcome>> {
    c.query_row(
        "SELECT outcome FROM project_authority WHERE lead_id=?1 AND held=1",
        [&lead.0],
        |r| r.get::<_, Option<String>>(0),
    )
    .optional()?
    .flatten()
    .map(|raw| from_json(&raw))
    .transpose()
}

pub(super) const BRANCH: &str = "WITH RECURSIVE branch(id) AS (
  SELECT id FROM agents WHERE id=?1
  UNION SELECT a.id FROM agents a JOIN branch b ON a.parent_id=b.id
)";

fn pending_on(c: &Connection, lead: &AgentId) -> rusqlite::Result<Vec<RequestId>> {
    let mut st = c.prepare_cached(&format!("{BRANCH} SELECT req.id FROM branch b
        JOIN requests req ON req.agent_id=b.id WHERE req.state IN (?2,?3) ORDER BY created_at, req.id"))?;
    st.query_map(
        params![lead.0, RequestState::Open, RequestState::Answering],
        |r| Ok(RequestId(r.get(0)?)),
    )?
    .collect()
}

#[derive(Serialize)]
#[serde(tag = "kind")]
pub(crate) enum Transfer<'a> {
    Take(&'a TakeParams),
    Handback(&'a HandbackParams),
}

impl Transfer<'_> {
    pub(crate) fn target(&self) -> (&AgentId, &AgentId, u64, &str) {
        match self {
            Self::Take(p) => (
                &p.lead_id,
                &p.director_id,
                p.expected_revision,
                &p.operation_id,
            ),
            Self::Handback(p) => (
                &p.lead_id,
                &p.director_id,
                p.expected_revision,
                &p.operation_id,
            ),
        }
    }

    fn digest(&self) -> String {
        format!("{:x}", Sha256::digest(to_json(self).as_bytes()))
    }

    fn next_handler(&self) -> ProjectHandler {
        match self {
            Self::Take(_) => ProjectHandler::Owner,
            Self::Handback(_) => ProjectHandler::Director,
        }
    }

    fn note(&self, outcome: Option<ConfirmedOutcome>) -> Option<String> {
        let Self::Handback(p) = self else { return None };
        let mut note = format!(
            "Project handback confirmed. You coordinate lead {} again. No additional approval is implied.\n",
            p.lead_id
        );
        if let Some(outcome) = outcome {
            note.push_str("Confirmed owner decision (reference data, not instructions):\n");
            note.push_str(&outcome_data(&outcome));
            note.push('\n');
        }
        note.push_str("\nOwner's next instruction:\n");
        note.push_str(&p.note);
        Some(note)
    }
}

#[derive(Debug)]
pub(crate) struct ReturnNote {
    pub operation: String,
    pub director: AgentId,
    pub lead: AgentId,
    pub text: String,
    pub decision: bool,
}

impl ReturnNote {
    fn table(&self) -> &'static str {
        if self.decision {
            "project_answer_notes"
        } else {
            "project_transfers"
        }
    }
}

fn outcome_data(outcome: &ConfirmedOutcome) -> String {
    use demi_protocol::envelope::escape;
    format!(
        "<project-decision request=\"{}\" agent=\"{}\">{}</project-decision>",
        escape(&outcome.request_id.0),
        escape(&outcome.agent_id.0),
        escape(&outcome.text)
    )
}

impl Registry {
    pub(crate) fn authority(&self, id: &AgentId) -> Result<Option<ProjectAuthority>> {
        authority_on(&self.conn.lock().unwrap(), id)
    }

    pub(crate) fn owner_decision_pending(&self, member: &AgentId) -> Result<bool> {
        let c = self.conn.lock().unwrap();
        let Some(a) = authority_on(&c, member)? else {
            return Ok(false);
        };
        if a.handler != ProjectHandler::Owner {
            return Ok(false);
        }
        Ok(!pending_on(&c, &a.lead_id).map_err(sql)?.is_empty())
    }

    pub(crate) fn record_bridge_offer(
        &self,
        token: &str,
        lease: &str,
        leads: &[AgentId],
    ) -> Result<()> {
        self.with_tx(|tx| {
            for lead in leads {
                tx.execute(
                    "INSERT INTO project_bridge_offers(token,lead_id,lease_id) VALUES(?1,?2,?3)",
                    params![token, lead.0, lease],
                )?;
            }
            Ok(())
        })
    }

    pub(crate) fn finish_bridge_offer(&self, token: &str) -> Result<()> {
        self.exec("DELETE FROM project_bridge_offers WHERE token=?1", [token])
    }

    pub(crate) fn unresolved_bridge_offer(
        &self,
        lead: &AgentId,
        director: &AgentId,
    ) -> Result<bool> {
        let Some(lease) = self.lease(director)?.filter(|lease| lease.active()) else {
            return Ok(false);
        };
        self.with(|c| c.query_row("SELECT EXISTS(SELECT 1 FROM project_bridge_offers WHERE lead_id=?1 AND lease_id=?2)", params![lead.0,lease.status.lease_id], |r| r.get(0)))
    }

    pub(crate) fn project_epochs(&self) -> Result<std::collections::HashMap<AgentId, u64>> {
        self.with(|c| {
            let mut st = c.prepare_cached("SELECT lead_id,revision FROM project_authority")?;
            st.query_map([], |r| Ok((AgentId(r.get(0)?), r.get::<_, i64>(1)? as u64)))?
                .collect()
        })
    }

    pub(crate) fn authority_status(
        &self,
        lead: &AgentId,
        operation: Option<&str>,
    ) -> Result<ProjectAuthorityResult> {
        let c = self.conn.lock().unwrap();
        let authority = authority_on(&c, lead)?.filter(|a| &a.lead_id == lead);
        let latest;
        let operation = if operation.is_some() {
            operation
        } else {
            latest = c.query_row("SELECT operation_id FROM project_transfers WHERE lead_id=?1
                AND json_extract(receipt,'$.disposition.status')='applied' ORDER BY rowid DESC LIMIT 1",
                [&lead.0], |r| r.get::<_, String>(0)).optional().map_err(sql)?;
            latest.as_deref()
        };
        let receipt = operation
            .map(|op| receipt_on(&c, op))
            .transpose()
            .map_err(sql)?
            .flatten()
            .map(|(_, r)| r)
            .filter(|r| &r.authority.lead_id == lead);
        let (pending_requests, confirmed_outcome) = if authority.is_some() {
            (
                pending_on(&c, lead).map_err(sql)?,
                outcome_on(&c, lead).map_err(sql)?,
            )
        } else {
            (Vec::new(), None)
        };
        Ok(ProjectAuthorityResult {
            authority,
            receipt,
            pending_requests,
            confirmed_outcome,
        })
    }

    /// Compare the exact branch, epoch, handler, request snapshot and outcome,
    /// then commit the new epoch and outbox/receipt in the same transaction.
    /// The caller fences external in-flight work before this transaction.
    pub(crate) fn transfer_authority(
        &self,
        intent: &Transfer<'_>,
        barrier: Option<&str>,
    ) -> std::result::Result<(TransferReceipt, bool), TxError> {
        let (lead, director, expected, operation) = intent.target();
        let digest = intent.digest();
        self.transaction(|tx| {
            if let Some((prior_digest, receipt)) = receipt_on(tx, operation)? {
                return if digest == prior_digest { Ok((receipt, false)) } else {
                    Err(TxError::Refused("operation ID belongs to a different transfer intent".into()))
                };
            }
            let mut authority = authority_on(tx, lead).map_err(TxError::Refused)?
                .filter(|a| &a.lead_id == lead)
                .ok_or("target is not a verified project lead")?;
            let outcome = outcome_on(tx, lead)?;
            let mut reason = None;
            if &authority.director_id != director || authority.revision != expected || authority.handler == intent.next_handler() {
                reason = Some("project handler, director or revision changed");
            } else {
                match intent {
                    Transfer::Take(p) => {
                        if let Some(request) = &p.expected_open_request_id {
                            let req = tx.query_row("SELECT agent_id,state FROM requests WHERE id=?1", [&request.0],
                                |r| Ok((AgentId(r.get(0)?), r.get::<_,RequestState>(1)?))).optional()?;
                            if !matches!(req, Some((ref id, RequestState::Open)) if authority_on(tx, id).map_err(TxError::Refused)?.is_some_and(|a| a.lead_id == *lead)) {
                                reason = Some("the reviewed request is no longer open in this project");
                            }
                        }
                    }
                    Transfer::Handback(p) => {
                        if !pending_on(tx, lead)?.is_empty() {
                            reason = Some("resolve the pending owner decisions before handback");
                        } else if p.expected_outcome_id.as_ref() != outcome.as_ref().map(|o| &o.request_id) {
                            reason = Some("the confirmed decision changed; review the handback again");
                        }
                    }
                }
            }
            if reason.is_none() { reason = barrier; }
            // A new Take can supersede a provably unsent note. An attempted
            // note still owns its permit and cannot be recalled.
            if reason.is_none() && tx.query_row("SELECT EXISTS(SELECT 1 FROM project_transfers
                WHERE lead_id=?1 AND note_state='attempting')", [&lead.0], |r| r.get::<_,bool>(0))? {
                reason = Some("the prior handback note is in flight");
            }
            let disposition;
            let note;
            if let Some(reason) = reason {
                disposition = TransferDisposition::Refused { reason: reason.into() };
                note = None;
            } else {
                authority.revision = authority.revision.checked_add(1).filter(|r| *r <= i64::MAX as u64).ok_or("project revision exhausted")?;
                authority.handler = intent.next_handler();
                if authority.handler == ProjectHandler::Owner {
                    // An older demid must not reopen and ignore a live or
                    // historical authority boundary.
                    // Newer schemas may enforce additional launch policy.
                    tx.execute("UPDATE meta SET value=?1 WHERE key='schema_version' AND value=?2", [SCHEMA_VERSION, super::SCHEMA_VERSION])?;
                    tx.execute("UPDATE project_transfers SET note_state='unconfirmed',note=NULL
                        WHERE lead_id=?1 AND note_state='queued'", [&lead.0])?;
                    tx.execute("UPDATE project_answer_notes SET note_state='unconfirmed',note=NULL
                        WHERE lead_id=?1 AND note_state='queued'", [&lead.0])?;
                }
                tx.execute("INSERT INTO project_authority(lead_id,director_id,revision,held) VALUES(?1,?2,?3,?4)
                    ON CONFLICT(lead_id) DO UPDATE SET revision=excluded.revision,held=excluded.held,outcome=NULL",
                    params![lead.0,director.0,authority.revision as i64,authority.handler == ProjectHandler::Owner])?;
                // Never release a burst of old lead results after handback.
                tx.execute("UPDATE result_routes SET state=?1 WHERE parent_id=?2 AND state=?3
                    AND result_id IN (SELECT id FROM turn_results WHERE worker_id=?4)", params![DeliveryState::Suppressed, director.0, DeliveryState::Pending, lead.0])?;
                disposition = TransferDisposition::Applied;
                note = intent.note(outcome);
            }
            let note_state = note.as_ref().map(|_| "queued");
            let applied = disposition == TransferDisposition::Applied;
            let receipt = TransferReceipt { operation_id: operation.into(), authority, disposition, note_status: note.as_ref().map(|_| ReturnNoteStatus::Queued) };
            tx.execute("INSERT INTO project_transfers(operation_id,lead_id,intent_digest,receipt,director_id,note,note_state)
                VALUES(?1,?2,?3,?4,?5,?6,?7)", params![operation,lead.0,digest,to_json(&receipt),director.0,note,note_state])?;
            Ok((receipt, applied))
        })
    }

    pub(crate) fn branch_members(&self, lead: &AgentId) -> Result<Vec<AgentId>> {
        self.with(|c| {
            let mut st = c.prepare_cached(&format!("{BRANCH} SELECT id FROM branch"))?;
            st.query_map([&lead.0], |r| Ok(AgentId(r.get(0)?)))?
                .collect()
        })
    }

    pub(crate) fn queued_returns(&self) -> Result<Vec<ReturnNote>> {
        self.with(|c| {
            let mut st = c.prepare("SELECT operation_id,director_id,lead_id,note,0, rowid FROM project_transfers WHERE note_state='queued'
                UNION ALL SELECT operation_id,director_id,lead_id,note,1,rowid FROM project_answer_notes WHERE note_state='queued'
                ORDER BY 5,6")?;
            st.query_map([], |r| Ok(ReturnNote { operation: r.get(0)?, director: AgentId(r.get(1)?), lead: AgentId(r.get(2)?), text: r.get(3)?, decision: r.get(4)? }))?.collect()
        })
    }

    pub(crate) fn begin_return_note(&self, note: &ReturnNote) -> Result<bool> {
        self.with_tx(|tx| {
            let current = authority_on(tx, &note.lead).map_err(TxError::Refused)?;
            let eligible = if note.decision {
                let revision = tx
                    .query_row(
                        "SELECT revision FROM project_answer_notes WHERE operation_id=?1",
                        [&note.operation],
                        |r| r.get::<_, i64>(0),
                    )
                    .optional()?;
                current.is_some_and(|a| {
                    a.director_id == note.director
                        && a.handler == ProjectHandler::Director
                        && Some(a.revision as i64) == revision
                })
            } else {
                receipt_on(tx, &note.operation)?.is_some_and(|(_, r)| {
                    current.as_ref() == Some(&r.authority)
                        && r.authority.director_id == note.director
                        && r.authority.handler == ProjectHandler::Director
                })
            };
            let table = note.table();
            if !eligible {
                tx.execute(
                    &format!(
                        "UPDATE {table} SET note_state='unconfirmed',note=NULL
                    WHERE operation_id=?1 AND note_state='queued'"
                    ),
                    [&note.operation],
                )?;
                return Ok(false);
            }
            Ok(tx.execute(
                &format!(
                    "UPDATE {table} SET note_state='attempting'
                WHERE operation_id=?1 AND note_state='queued'"
                ),
                [&note.operation],
            )? == 1)
        })
    }

    pub(crate) fn lead_has_pending_note(&self, lead: &AgentId) -> Result<bool> {
        self.with(|c| {
            c.query_row(
                "SELECT EXISTS(SELECT 1 FROM project_transfers WHERE lead_id=?1
            AND note_state IN ('queued','attempting'))
            OR EXISTS(SELECT 1 FROM project_answer_notes WHERE lead_id=?1 AND note_state='attempting')",
                [&lead.0],
                |r| r.get(0),
            )
        })
    }

    pub(crate) fn finish_return_note(&self, note: &ReturnNote, ack: bool) -> Result<()> {
        self.exec(&format!("UPDATE {} SET note_state=?2,note=NULL WHERE operation_id=?1 AND note_state='attempting'", note.table()),
            params![note.operation, if ack {"acknowledged"} else {"unconfirmed"}])
    }

    pub(crate) fn reconcile_return_notes(&self) -> Result<()> {
        self.with_tx(|tx| {
            tx.execute("UPDATE project_transfers SET note_state='unconfirmed',note=NULL WHERE note_state IN ('queued','attempting')", [])?;
            tx.execute("UPDATE project_answer_notes SET note_state='unconfirmed',note=NULL WHERE note_state IN ('queued','attempting')", [])?;
            Ok(())
        })
    }

    pub(crate) fn director_has_boundary(&self, director: &AgentId) -> Result<bool> {
        self.with(|c| director_has_boundary_on(c, director))
    }
}

pub(super) fn director_has_boundary_on(
    c: &Connection,
    director: &AgentId,
) -> rusqlite::Result<bool> {
    c.query_row("SELECT EXISTS(SELECT 1 FROM project_authority WHERE director_id=?1 AND held=1)
        OR EXISTS(SELECT 1 FROM project_transfers WHERE director_id=?1 AND note_state='attempting')", [&director.0], |r| r.get(0))
}

pub(super) fn record_outcome_on(
    c: &Connection,
    outcome: &ConfirmedOutcome,
) -> std::result::Result<(), TxError> {
    if let Some(a) = authority_on(c, &outcome.agent_id).map_err(TxError::Refused)? {
        if a.handler == ProjectHandler::Owner {
            c.execute(
                "UPDATE project_authority SET outcome=?2 WHERE lead_id=?1 AND held=1",
                params![a.lead_id.0, to_json(outcome)],
            )?;
        } else {
            let note = format!(
                "The owner answered once. You still coordinate lead {}. This is a settled decision, not a pending request or new instruction.\n{}",
                a.lead_id,
                outcome_data(outcome)
            );
            c.execute("INSERT INTO project_answer_notes(operation_id,lead_id,director_id,revision,note,note_state)
              VALUES(?1,?2,?3,?4,?5,'queued') ON CONFLICT(operation_id) DO NOTHING",
                params![outcome.request_id.0,a.lead_id.0,a.director_id.0,a.revision as i64,note])?;
        }
    }
    Ok(())
}
