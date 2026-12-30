//! Durable authority epochs, idempotency receipts, and a one-attempt return note.

use std::collections::HashSet;

use demi_protocol::authority::{
    ConfirmedOutcome, HandbackParams, HandbackQuietParams, ProjectAuthority,
    ProjectAuthorityResult, ProjectHandler, ReturnNoteStatus, TakeArchiveParams, TakeParams,
    TransferDisposition, TransferReceipt,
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
                None => receipt.note_status,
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
    TakeQuiet(&'a TakeParams),
    HandbackQuiet(&'a HandbackQuietParams),
    HandbackLive(&'a HandbackQuietParams),
    TakeArchive(&'a TakeArchiveParams),
}

impl Transfer<'_> {
    pub(crate) fn target(&self) -> (&AgentId, &AgentId, u64, &str) {
        match *self {
            Self::Take(p)
            | Self::TakeQuiet(p)
            | Self::TakeArchive(TakeArchiveParams { take: p, .. }) => (
                &p.lead_id,
                &p.director_id,
                p.expected_revision,
                &p.operation_id,
            ),
            Self::HandbackQuiet(p) | Self::HandbackLive(p) => (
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

    pub(crate) fn next_handler(&self) -> ProjectHandler {
        match self {
            Self::Take(_) | Self::TakeQuiet(_) | Self::TakeArchive(_) => ProjectHandler::Owner,
            Self::HandbackQuiet(_) | Self::HandbackLive(_) => ProjectHandler::Director,
        }
    }

    pub(crate) fn is_quiet(&self) -> bool {
        !matches!(self, Self::Take(_))
    }
}

/// Retain the original tagged encoding for historical lookup only. There is
/// deliberately no corresponding variant in the write intent above.
fn legacy_handback_digest(params: &HandbackParams) -> String {
    #[derive(Serialize)]
    #[serde(tag = "kind")]
    enum HistoricalIntent<'a> {
        Handback(&'a HandbackParams),
    }
    format!(
        "{:x}",
        Sha256::digest(to_json(&HistoricalIntent::Handback(params)).as_bytes())
    )
}

#[test]
fn legacy_handback_digest_preserves_the_original_tagged_bytes() {
    let params = HandbackParams {
        lead_id: "lead".into(),
        director_id: "director".into(),
        expected_revision: 7,
        operation_id: "original".into(),
        expected_outcome_id: None,
        note: "Exact\noriginal wording.".into(),
    };
    let original = br#"{"kind":"Handback","leadId":"lead","directorId":"director","expectedRevision":7,"operationId":"original","expectedOutcomeId":null,"note":"Exact\noriginal wording."}"#;
    assert_eq!(
        legacy_handback_digest(&params),
        format!("{:x}", Sha256::digest(original))
    );
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PendingProjectNote {
    ReturnQueued,
    ReturnDelivering,
    AnswerQueued,
    AnswerDelivering,
}

impl PendingProjectNote {
    pub(crate) fn refusal(self, name: &str, director: &AgentId) -> String {
        let status = match self {
            Self::ReturnQueued => "Handback applied. Its earlier delivery is queued for",
            Self::ReturnDelivering => "Handback applied. Its earlier delivery is in progress to",
            Self::AnswerQueued => "Answer recorded. Decision relay queued for",
            Self::AnswerDelivering => "Answer recorded. Decision relay being delivered to",
        };
        format!(
            "At refusal: {status} {name} ({director}). Wait for that delivery to settle. Do not resend it."
        )
    }
}

/// A reviewed list, not a count or "all pending" wildcard. Do not offer
/// archive while any notice has crossed into an external delivery attempt.
fn archivable_on(c: &Connection, lead: &AgentId) -> rusqlite::Result<Vec<String>> {
    if matches!(
        pending_project_note_on(c, lead, true)?,
        Some(PendingProjectNote::ReturnDelivering | PendingProjectNote::AnswerDelivering)
    ) {
        return Ok(Vec::new());
    }
    let mut st=c.prepare_cached("SELECT operation_id FROM project_transfers WHERE lead_id=?1 AND note_state='queued'
        UNION ALL SELECT operation_id FROM project_answer_notes WHERE lead_id=?1 AND note_state='queued' ORDER BY 1")?;
    st.query_map([&lead.0], |row| row.get(0))?.collect()
}

fn archive_on(c: &Connection, lead: &AgentId) -> rusqlite::Result<()> {
    // Keep the canonical answer and idempotency records, never the outgoing
    // prompt. An attempted note is never eligible for this operation.
    c.execute("UPDATE project_answer_notes SET note_state='unconfirmed',note=NULL WHERE lead_id=?1 AND note_state='queued'",[&lead.0])?;
    if c.execute("UPDATE project_transfers SET note_state=NULL,note=NULL,receipt=json_set(receipt,'$.noteStatus','archived')
        WHERE lead_id=?1 AND note_state='queued'",[&lead.0])? > 0 {
        // Older readers cannot decode the archived receipt variant.
        super::live_schema::activate(c)?;
    }
    Ok(())
}

fn pending_project_note_on(
    c: &Connection,
    lead: &AgentId,
    include_queued_answers: bool,
) -> rusqlite::Result<Option<PendingProjectNote>> {
    c.query_row(
        "SELECT
         EXISTS(SELECT 1 FROM project_transfers WHERE lead_id=?1 AND note_state='attempting'),
         EXISTS(SELECT 1 FROM project_answer_notes WHERE lead_id=?1 AND note_state='attempting'),
         EXISTS(SELECT 1 FROM project_transfers WHERE lead_id=?1 AND note_state='queued'),
         ?2 AND EXISTS(SELECT 1 FROM project_answer_notes WHERE lead_id=?1 AND note_state='queued')",
        params![lead.0, include_queued_answers],
        |r| {
            Ok(if r.get(0)? {
                Some(PendingProjectNote::ReturnDelivering)
            } else if r.get(1)? {
                Some(PendingProjectNote::AnswerDelivering)
            } else if r.get(2)? {
                Some(PendingProjectNote::ReturnQueued)
            } else if r.get(3)? {
                Some(PendingProjectNote::AnswerQueued)
            } else {
                None
            })
        },
    )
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

const LEGACY_HANDBACK_DISABLED: &str = "Handback with a note is no longer supported. Use an up-to-date client and choose Hand back project (Space p h) to return without sending a message.";

impl Registry {
    /// An old client may retrieve the exact historical note receipt; it
    /// cannot record another transfer, even when its observed epoch matches.
    pub(crate) fn historical_handback(
        &self,
        params: &HandbackParams,
    ) -> std::result::Result<TransferReceipt, TxError> {
        let c = self.conn.lock().unwrap();
        match receipt_on(&c, &params.operation_id)? {
            Some((digest, receipt)) if digest == legacy_handback_digest(params) => Ok(receipt),
            Some(_) => Err("operation ID belongs to a different transfer intent".into()),
            None => Err(LEGACY_HANDBACK_DISABLED.into()),
        }
    }

    /// Seed the persisted facts of an already-accepted old operation in an
    /// isolated test registry. This is not a second submission path.
    #[cfg(test)]
    pub(crate) fn seed_historical_handback(&self, p: &HandbackParams) -> TransferReceipt {
        let outcome = self.with(|c| outcome_on(c, &p.lead_id)).unwrap();
        assert_eq!(
            p.expected_outcome_id.as_ref(),
            outcome.as_ref().map(|o| &o.request_id)
        );
        let quiet = HandbackQuietParams {
            lead_id: p.lead_id.clone(),
            director_id: p.director_id.clone(),
            expected_revision: p.expected_revision,
            operation_id: p.operation_id.clone(),
        };
        let (mut receipt, changed) = self
            .transfer_authority(&Transfer::HandbackQuiet(&quiet), None)
            .unwrap();
        assert!(changed && receipt.disposition == TransferDisposition::Applied);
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
        receipt.note_status = Some(ReturnNoteStatus::Queued);
        let rows = self.with(|c| c.execute(
            "UPDATE project_transfers SET intent_digest=?2,receipt=?3,note=?4,note_state='queued' WHERE operation_id=?1",
            params![p.operation_id, legacy_handback_digest(p), to_json(&receipt), note],
        )).unwrap();
        assert_eq!(rows, 1);
        receipt
    }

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
        let protected_members = if authority
            .as_ref()
            .is_some_and(|a| a.handler == ProjectHandler::Director)
        {
            c.prepare_cached("SELECT agent_id FROM project_live_work WHERE lead_id=?1 AND active=1 ORDER BY agent_id")
                .map_err(sql)?.query_map([&lead.0],|r|r.get(0).map(AgentId))
                .map_err(sql)?.collect::<rusqlite::Result<Vec<_>>>().map_err(sql)?
        } else {
            Vec::new()
        };
        Ok(ProjectAuthorityResult {
            protected_members,
            authority,
            receipt,
            pending_requests,
            confirmed_outcome,
            queued_notice_ids: archivable_on(&c, lead).map_err(sql)?,
        })
    }

    /// Compare the exact branch, epoch, handler and any reviewed request,
    /// then commit the new epoch and receipt in the same transaction.
    /// The caller fences external in-flight work before this transaction.
    #[cfg(test)]
    pub(crate) fn transfer_authority(
        &self,
        intent: &Transfer<'_>,
        barrier: Option<&str>,
    ) -> std::result::Result<(TransferReceipt, bool), TxError> {
        self.transfer_with_work(intent, barrier, &[])
    }

    pub(crate) fn transfer_with_work(
        &self,
        intent: &Transfer<'_>,
        barrier: Option<&str>,
        protected: &[AgentId],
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
            let mut reason = None;
            if &authority.director_id != director || authority.revision != expected || authority.handler == intent.next_handler() {
                reason = Some("project handler, director or revision changed".to_owned());
            } else {
                match *intent {
                    Transfer::Take(p) | Transfer::TakeQuiet(p) | Transfer::TakeArchive(TakeArchiveParams{take:p,..}) => {
                        if let Some(request) = &p.expected_open_request_id {
                            let req = tx.query_row("SELECT agent_id,state FROM requests WHERE id=?1", [&request.0],
                                |r| Ok((AgentId(r.get(0)?), r.get::<_,RequestState>(1)?))).optional()?;
                            if !matches!(req, Some((ref id, RequestState::Open)) if authority_on(tx, id).map_err(TxError::Refused)?.is_some_and(|a| a.lead_id == *lead)) {
                                reason = Some("the reviewed request is no longer open in this project".to_owned());
                            }
                        } else if !matches!(intent, Transfer::Take(_)) && !pending_on(tx, lead)?.is_empty() {
                            reason = Some("a decision is pending in this project; use Inbox to review the request before taking over".to_owned());
                        }
                    }
                    Transfer::HandbackLive(_) => {}
                    Transfer::HandbackQuiet(_) => {
                        if !pending_on(tx, lead)?.is_empty() {
                            reason = Some("resolve the pending owner decisions before handback".to_owned());
                        }
                    }
                }
            }
            if reason.is_none() && let Transfer::TakeArchive(p) = intent {
                let mut pending = pending_on(tx, lead)?;
                pending.sort_unstable_by(|a, b| a.0.cmp(&b.0));
                if pending != p.expected_request_ids {
                    reason = Some("the reviewed requests changed; check the project again".into());
                } else if p.expected_notice_ids.is_empty() || archivable_on(tx,lead)? != p.expected_notice_ids {
                    reason = Some("queued notices changed or delivery started; check the project again".into());
                }
            }
            // Ordinary Take must never cancel a queued or attempting delivery.
            if reason.is_none() && matches!(intent, Transfer::Take(_) | Transfer::TakeQuiet(_))
                && let Some(note) = pending_project_note_on(tx, lead, true)?
            {
                let name: String = tx.query_row("SELECT name FROM agents WHERE id=?1", [&director.0], |r| r.get(0))?;
                let mut explanation = note.refusal(&name, director);
                if matches!(intent,Transfer::TakeQuiet(_)) && !archivable_on(tx,lead)?.is_empty() {
                    explanation.push_str(" Or use Space p c to review archive and take over.");
                }
                reason = Some(explanation);
            }
            if reason.is_none() { reason = barrier.map(str::to_owned); }
            // Keep the existing Handback barrier for a historical delivery
            // which already owns its permit.
            if reason.is_none() && matches!(intent, Transfer::HandbackQuiet(_) | Transfer::HandbackLive(_))
                && tx.query_row("SELECT EXISTS(SELECT 1 FROM project_transfers
                WHERE lead_id=?1 AND note_state='attempting')", [&lead.0], |r| r.get::<_,bool>(0))?
            {
                reason = Some("earlier handback delivery is in progress; wait for it to settle before transferring".to_owned());
            }
            let disposition = if let Some(reason) = reason {
                TransferDisposition::Refused { reason }
            } else {
                authority.revision = authority.revision.checked_add(1).filter(|r| *r <= i64::MAX as u64).ok_or("project revision exhausted")?;
                authority.handler = intent.next_handler();
                match intent {
                    Transfer::HandbackLive(_) => super::live::protect_on(tx,&authority,protected)?,
                    Transfer::TakeArchive(_) => archive_on(tx,lead)?,
                    _ => {}
                }
                if authority.handler == ProjectHandler::Owner {
                    // An older demid must not reopen and ignore a live or
                    // historical authority boundary.
                    // Newer schemas may enforce additional launch policy.
                    tx.execute("UPDATE meta SET value=?1 WHERE key='schema_version' AND value=?2", [SCHEMA_VERSION, super::SCHEMA_VERSION])?;
                }
                tx.execute("INSERT INTO project_authority(lead_id,director_id,revision,held) VALUES(?1,?2,?3,?4)
                    ON CONFLICT(lead_id) DO UPDATE SET revision=excluded.revision,held=excluded.held,outcome=NULL",
                    params![lead.0,director.0,authority.revision as i64,authority.handler == ProjectHandler::Owner])?;
                // Never release a burst of old lead results after handback.
                tx.execute("UPDATE result_routes SET state=?1 WHERE parent_id=?2 AND state=?3
                    AND result_id IN (SELECT id FROM turn_results WHERE worker_id=?4)", params![DeliveryState::Suppressed, director.0, DeliveryState::Pending, lead.0])?;
                TransferDisposition::Applied
            };
            let applied = disposition == TransferDisposition::Applied;
            let receipt = TransferReceipt { operation_id: operation.into(), authority, disposition, note_status: None };
            tx.execute("INSERT INTO project_transfers(operation_id,lead_id,intent_digest,receipt,director_id)
                VALUES(?1,?2,?3,?4,?5)", params![operation,lead.0,digest,to_json(&receipt),director.0])?;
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
            // Leave the note queued until removal commits or its guard drops.
            if self.removing.lock().unwrap().contains(&note.lead) {
                return Ok(false);
            }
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

    /// Keep the lead removal fence: a return owns it from the queue, while
    /// an answer relay owns it only once delivery is attempting.
    pub(crate) fn pending_project_note(
        &self,
        lead: &AgentId,
    ) -> Result<Option<PendingProjectNote>> {
        self.with(|c| pending_project_note_on(c, lead, false))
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

pub(super) const PROJECT_DELIVERY_PENDING: &str =
    "project delivery pending; wait for it to settle before removing the lead";

/// Retire the exact lead in the agent deletion transaction, not by handing
/// it back. The outcome belongs to the hold; operation receipts outlive it.
pub(super) fn retire_lead_on(c: &Connection, lead: &AgentId) -> std::result::Result<(), TxError> {
    // Keep the durable fence even for registry-only removal.
    if pending_project_note_on(c, lead, false)?.is_some() {
        return Err(PROJECT_DELIVERY_PENDING.into());
    }
    c.execute(
        "UPDATE project_answer_notes SET note_state='unconfirmed',note=NULL
         WHERE lead_id=?1 AND note_state='queued'",
        [&lead.0],
    )?;
    c.execute("DELETE FROM project_authority WHERE lead_id=?1", [&lead.0])?;
    Ok(())
}

pub(super) fn director_has_boundary_on(
    c: &Connection,
    director: &AgentId,
) -> rusqlite::Result<bool> {
    c.query_row("SELECT EXISTS(SELECT 1 FROM project_authority WHERE director_id=?1 AND held=1)
        OR EXISTS(SELECT 1 FROM project_transfers WHERE director_id=?1 AND note_state='attempting')
        OR EXISTS(SELECT 1 FROM project_answer_notes WHERE director_id=?1 AND note_state='attempting')", [&director.0], |r| r.get(0))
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
        } else if !c.query_row(
            "SELECT EXISTS(SELECT 1 FROM project_private_requests WHERE request_id=?1)",
            [&outcome.request_id.0],
            |r| r.get::<_, bool>(0),
        )? {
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
