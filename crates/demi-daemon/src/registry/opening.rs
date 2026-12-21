//! Keep a lightweight opening durable until its actor actually claims it.
use super::*;
use crate::admission::{LaunchIntent, Prompt};
use demi_protocol::daemon::{InterruptResult, SendMode};
use demi_protocol::project::ProjectRecoverHeldParams;
use serde::Deserialize;

// Same draft schema as lightweight leads. A fresh opaque ID for each held
// batch prevents a stale client from recovering a new, same-size batch.
pub(super) const DDL: &str = "
CREATE TABLE IF NOT EXISTS lightweight_held_batches(
    lead_id TEXT PRIMARY KEY NOT NULL REFERENCES lightweight_leads(lead_id) ON DELETE CASCADE,
    token TEXT NOT NULL
);
-- An exact owner status lookup can recover a committed but lost reply.
-- It is historical, stays private, and is deleted with the project lead.
CREATE TABLE IF NOT EXISTS lightweight_held_recovery_receipts(
    lead_id TEXT NOT NULL REFERENCES lightweight_leads(lead_id) ON DELETE CASCADE,
    revision INTEGER NOT NULL,
    token TEXT NOT NULL,
    cleared TEXT NOT NULL,
    PRIMARY KEY (lead_id, revision, token)
);
INSERT OR IGNORE INTO lightweight_held_batches
    SELECT lead_id, lower(hex(randomblob(16))) FROM lightweight_leads
    JOIN held_prompts ON agent_id=lead_id;
";

fn is_opening(c: &Connection, id: &AgentId, intent: &LaunchIntent) -> rusqlite::Result<bool> {
    let Some(prompt) = intent
        .prompt
        .as_ref()
        .filter(|p| p.origin == Origin::Human && p.mode == SendMode::Auto)
    else {
        return Ok(false);
    };
    if intent.followups.iter().any(|p| p.files.is_some()) {
        return Ok(false);
    }
    let receipt = c
        .query_row(
            "SELECT cr.intent_digest, cr.director_id FROM lightweight_creates cr
         JOIN lightweight_leads l ON l.lead_id=cr.lead_id WHERE l.lead_id=?1",
            [&id.0],
            |r| Ok((r.get::<_, String>(0)?, AgentId(r.get(1)?))),
        )
        .optional()?;
    Ok(receipt.is_some_and(|(digest, director)| {
        let opening = prompt.files.as_ref();
        opening.is_none_or(|f| &f.lead_id == id && f.files.draft.id == director)
            && digest == opening_digest(&prompt.text, opening.map(|f| &f.files))
    }))
}

fn unclaimed(
    c: &Connection,
    id: &AgentId,
    lifecycle: &Lifecycle,
) -> rusqlite::Result<Option<LaunchIntent>> {
    let intent = c
        .query_row(
            "SELECT a.intent FROM admissions a JOIN agents r ON r.id=a.agent_id
         WHERE a.agent_id=?1 AND r.lifecycle=?2 AND a.intent IS NOT NULL",
            params![id.0, to_json(lifecycle)],
            |r| from_json(&r.get::<_, String>(0)?),
        )
        .optional()?;
    match intent {
        Some(intent) if is_opening(c, id, &intent)? => Ok(Some(intent)),
        _ => Ok(None),
    }
}

impl Registry {
    pub(crate) fn matches_opening(&self, id: &AgentId, intent: &LaunchIntent) -> Result<bool> {
        self.with(|c| is_opening(c, id, intent))
    }

    /// The exact opening was accepted already, but the actor proved this
    /// attempt did not reach the possible-write queue. Keep it for explicit
    /// recovery or Send/Resume, never for automatic admission.
    pub(crate) fn hold_unwritten_opening_input(
        &self,
        id: &AgentId,
        prompts: Vec<Prompt>,
    ) -> Result<()> {
        self.with_tx(|tx| {
            let mut held = held_on(tx, id)?;
            held.extend(prompts);
            Self::set_held_on(tx, id, &held)?;
            Ok(())
        })
    }

    /// The FIFO no longer sees this reservation, but Stop, shutdown and
    /// startup can still hold its exact input until the actor claims it.
    /// All three operations below run under admission (or on startup).
    pub(crate) fn reserve_opening(
        &self,
        id: &AgentId,
        intent: &LaunchIntent,
    ) -> Result<Option<i64>> {
        self.with_tx(|tx| {
            if !is_opening(tx, id, intent)? {
                return Ok(None);
            }
            let seq = admission_seq(tx, id)?;
            let changed = tx.execute(
                "UPDATE agents SET lifecycle=?2, run_status=?3, updated_at=?4 WHERE id=?1 AND lifecycle=?5",
                params![id.0, to_json(&Lifecycle::Starting), to_json(&RunStatus::Starting), now_epoch_ms(), to_json(&Lifecycle::Queued)],
            )?;
            Ok(seq.filter(|_| changed != 0))
        })
    }

    pub(crate) fn claim_opening(&self, id: &AgentId, seq: i64) -> Result<Option<LaunchIntent>> {
        self.with_tx(|tx| {
            if admission_seq(tx, id)? != Some(seq) {
                return Ok(None);
            }
            let intent = unclaimed(tx, id, &Lifecycle::Starting)?;
            if let Some(opening) = &intent {
                // Startup proves the session and reads the private copies
                // before the actor can possibly send. A crash here must leave
                // this exact input recoverable, never in the runnable FIFO.
                if opening.has_file_opening() {
                    let mut held = held_on(tx, id)?;
                    held.extend(opening.prompt.iter().chain(&opening.followups).cloned());
                    Self::set_held_on(tx, id, &held)?;
                }
                tx.execute(
                    "UPDATE admissions SET intent=NULL WHERE agent_id=?1",
                    [&id.0],
                )?;
            }
            Ok(intent)
        })
    }

    /// Cross the possible-write boundary once. Even a new owner prompt
    /// appended while relaunching is not part of the prior held batch.
    pub(crate) fn take_file_opening(&self, id: &AgentId, opening: &LaunchIntent) -> Result<()> {
        let taken = self.with_tx(|tx| {
            let held = held_on(tx, id)?;
            if !opening.has_file_opening()
                || !is_opening(tx, id, opening)?
                || !held
                    .iter()
                    .eq(opening.prompt.iter().chain(&opening.followups))
            {
                return Ok(false);
            }
            Self::set_held_on(tx, id, &[])?;
            Ok(true)
        })?;
        taken
            .then_some(())
            .ok_or_else(|| "Held project opening changed; no files sent".into())
    }

    pub(crate) fn hold_opening(
        &self,
        id: &AgentId,
        from: &Lifecycle,
        to: &Lifecycle,
    ) -> Result<bool> {
        self.with_tx(|tx| {
            let Some(intent) = unclaimed(tx, id, from)? else {
                return Ok(false);
            };
            let mut held = held_on(tx, id)?;
            held.extend(intent.prompt);
            held.extend(intent.followups);
            Self::set_held_on(tx, id, &held)?;
            tx.execute(
                "UPDATE admissions SET intent=NULL WHERE agent_id=?1",
                [&id.0],
            )?;
            tx.execute(
                "UPDATE agents SET lifecycle=?2, run_status=?3, updated_at=?4 WHERE id=?1",
                params![id.0, to_json(to), to_json(&RunStatus::Idle), now_epoch_ms()],
            )?;
            Ok(true)
        })
    }

    pub(crate) fn held_batch_token(&self, id: &AgentId) -> Result<Option<String>> {
        self.with(|c| {
            let Some((token, prompts)) = held_batch_on(c, id)? else {
                return Ok(None);
            };
            Ok(prompts
                .iter()
                .any(|p| p.origin == Origin::Human)
                .then_some(token))
        })
    }

    pub(crate) fn recover_human_held(
        &self,
        p: &ProjectRecoverHeldParams,
    ) -> std::result::Result<InterruptResult, TxError> {
        let revision =
            i64::try_from(p.authority.revision).map_err(|_| "invalid authority revision")?;
        self.transaction(|tx| {
            let (_, prompts) = held_batch_on(tx, &p.id)?
                .filter(|(token, _)| token == &p.expected_held_recovery)
                .ok_or("held input changed; refresh this project before trying again")?;
            let (human, retained): (Vec<_>, Vec<_>) =
                prompts.into_iter().partition(|p| p.origin == Origin::Human);
            if human.is_empty() {
                return Err("there is no unsent owner input to recover".into());
            }
            Self::set_held_on(tx, &p.id, &retained)?;
            // Recovery explicitly releases these witnesses. A caption is
            // editable owner text, never a way to reconstruct attachments.
            let files = human.iter().any(|p| p.files.is_some());
            let receipt = InterruptResult {
                cleared: human.into_iter()
                    .filter(|p| p.files.is_none() || !p.text.trim().is_empty())
                    .map(|p| p.text).collect(),
                held_queue_warning: files.then(|| {
                    "Re-attach files before sending. Recovery returns text only and sends nothing.".into()
                }),
                ..InterruptResult::default()
            };
            let stored = if files { to_json(&receipt) } else { to_json(&receipt.cleared) };
            tx.execute("INSERT INTO lightweight_held_recovery_receipts(lead_id, revision, token, cleared) VALUES (?1, ?2, ?3, ?4)",
                params![p.id.0, revision, p.expected_held_recovery, stored])?;
            Ok(receipt)
        })
    }

    pub(crate) fn last_held_recovery(
        &self,
        id: &AgentId,
    ) -> Result<Option<ProjectRecoverHeldParams>> {
        self.with(|c| {
            c.query_row(
                "SELECT revision, token FROM lightweight_held_recovery_receipts
                 WHERE lead_id=?1 AND revision>=0 ORDER BY rowid DESC LIMIT 1",
                [&id.0],
                |r| {
                    Ok(ProjectRecoverHeldParams {
                        id: id.clone(),
                        authority: demi_protocol::authority::AuthorityFence {
                            lead_id: id.clone(),
                            revision: r.get::<_, i64>(0)? as u64,
                        },
                        expected_held_recovery: r.get(1)?,
                    })
                },
            )
            .optional()
        })
    }

    pub(crate) fn held_recovery_status(
        &self,
        p: &ProjectRecoverHeldParams,
    ) -> Result<Option<InterruptResult>> {
        let Ok(revision) = i64::try_from(p.authority.revision) else {
            return Ok(None);
        };
        if p.id != p.authority.lead_id {
            return Ok(None);
        }
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Recovery {
            Text(Vec<String>),
            WithFiles(InterruptResult),
        }
        self.with(|c| {
            c.query_row("SELECT cleared FROM lightweight_held_recovery_receipts WHERE lead_id=?1 AND revision=?2 AND token=?3",
                params![p.id.0, revision, p.expected_held_recovery], |r| {
                    Ok(match from_json(&r.get::<_, String>(0)?)? {
                        Recovery::Text(cleared) => InterruptResult { cleared, ..InterruptResult::default() },
                        Recovery::WithFiles(receipt) => receipt,
                    })
                }).optional()
        })
    }

    pub(super) fn set_held_on(
        c: &Connection,
        id: &AgentId,
        prompts: &[Prompt],
    ) -> rusqlite::Result<()> {
        if prompts.is_empty() {
            c.execute("DELETE FROM held_prompts WHERE agent_id=?1", [&id.0])?;
        } else {
            c.execute(
                "INSERT OR REPLACE INTO held_prompts(agent_id, prompts) VALUES (?1, ?2)",
                params![id.0, to_json(&prompts)],
            )?;
            c.execute("INSERT OR REPLACE INTO lightweight_held_batches(lead_id, token)
                       SELECT lead_id, lower(hex(randomblob(16))) FROM lightweight_leads WHERE lead_id=?1", [&id.0])?;
        }
        Ok(())
    }
}

fn admission_seq(c: &Connection, id: &AgentId) -> rusqlite::Result<Option<i64>> {
    c.query_row(
        "SELECT seq FROM admissions WHERE agent_id=?1 AND intent IS NOT NULL",
        [&id.0],
        |r| r.get(0),
    )
    .optional()
}

fn held_batch_on(c: &Connection, id: &AgentId) -> rusqlite::Result<Option<(String, Vec<Prompt>)>> {
    c.query_row(
        "SELECT b.token, h.prompts FROM lightweight_held_batches b JOIN held_prompts h ON h.agent_id=b.lead_id
         WHERE b.lead_id=?1 AND NOT EXISTS (SELECT 1 FROM admissions WHERE agent_id=?1 AND intent IS NOT NULL)",
        [&id.0], |r| Ok((r.get(0)?, from_json(&r.get::<_, String>(1)?)?)),
    ).optional()
}

pub(super) fn held_on(c: &Connection, id: &AgentId) -> rusqlite::Result<Vec<Prompt>> {
    c.query_row(
        "SELECT prompts FROM held_prompts WHERE agent_id=?1",
        [&id.0],
        |r| from_json(&r.get::<_, String>(0)?),
    )
    .optional()
    .map(Option::unwrap_or_default)
}
