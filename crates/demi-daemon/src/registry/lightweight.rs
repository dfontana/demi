//! Durable lightweight lead identity; independent of branch authority.
use demi_protocol::{
    ids::AgentId,
    project::{
        ProjectCreateParams, ProjectCreateStatusParams, ProjectCreated, ProjectRenameParams,
        ProjectRenamed,
    },
};
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use super::{AgentRecord, Registry, TxError, from_json, now_epoch_ms, to_json};
use crate::{admission::LaunchIntent, util::Result};

#[cfg(test)]
mod tests;

pub(super) const SCHEMA_VERSION: &str = "4";
pub(crate) const MAX_NAME_BYTES: usize = 160;
const MAX_AUTO_NAME_COLUMNS: usize = 48;

pub(super) const DDL: &str = "
CREATE TABLE IF NOT EXISTS lightweight_leads(
    lead_id TEXT PRIMARY KEY NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
    name_revision INTEGER NOT NULL CHECK (name_revision > 0)
);
-- Receipts outlive lead and director rows. A historical request cannot
-- create another lead even after an explicit removal or a replacement.
CREATE TABLE IF NOT EXISTS lightweight_creates(
    operation_id TEXT PRIMARY KEY NOT NULL,
    director_id TEXT NOT NULL,
    lead_id TEXT UNIQUE NOT NULL,
    intent_digest TEXT NOT NULL,
    name TEXT NOT NULL
);
";

type Write<T> = std::result::Result<T, TxError>;

fn name_char_disallowed(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{061c}' | '\u{200e}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

// resolve_agent checks an exact name before a case-insensitive full ID.
// A label must never masquerade as a full ULID of this or a future agent.
fn full_id_label(name: &str) -> bool {
    let bytes = name.as_bytes();
    bytes.len() == 26
        && matches!(bytes[0], b'0'..=b'7')
        && bytes
            .iter()
            .all(|c| b"0123456789ABCDEFGHJKMNPQRSTVWXYZ".contains(&c.to_ascii_uppercase()))
}

fn name_taken(c: &Connection, name: &str) -> rusqlite::Result<bool> {
    c.query_row(
        "SELECT EXISTS(SELECT 1 FROM agents WHERE name=?1 OR id=?1)",
        [name],
        |row| row.get(0),
    )
}

fn clip_name(text: &str, bytes: usize, columns: usize) -> String {
    if text.len() <= bytes && text.width() <= columns {
        return text.to_owned();
    }
    let mut col = 0;
    let mut end = 0;
    let mut word_end = None;
    for (index, grapheme) in text.grapheme_indices(true) {
        let next = index + grapheme.len();
        let next_col = col + grapheme.width();
        if next + '…'.len_utf8() > bytes || next_col + 1 > columns {
            break;
        }
        if grapheme == " " && col >= columns / 2 {
            word_end = Some(index);
        }
        (end, col) = (next, next_col);
    }
    let prefix = text[..word_end.unwrap_or(end)].trim_end();
    if prefix.width() == 0 {
        "Project".into()
    } else {
        format!("{prefix}…")
    }
}

fn automatic_name(c: &Connection, prompt: &str) -> Write<String> {
    let base = prompt
        .split(['\n', '\r', '\u{2028}', '\u{2029}'])
        .map(|line| {
            line.split(|c: char| c.is_whitespace() || name_char_disallowed(c))
                .filter(|word| !word.is_empty())
                .collect::<Vec<_>>()
                .join(" ")
        })
        .find(|line| line.chars().any(|c| c.width().is_some_and(|w| w > 0)))
        .unwrap_or_else(|| "Project".into());
    let base = if full_id_label(&base) {
        format!("Project {base}")
    } else {
        base
    };
    let initial = clip_name(&base, MAX_NAME_BYTES, MAX_AUTO_NAME_COLUMNS);
    if !name_taken(c, &initial)? {
        return Ok(initial);
    }
    for i in 2u64.. {
        let suffix = format!(" ({i})");
        let name = format!(
            "{}{suffix}",
            clip_name(
                &base,
                MAX_NAME_BYTES - suffix.len(),
                MAX_AUTO_NAME_COLUMNS - suffix.len()
            )
        );
        if !name_taken(c, &name)? {
            return Ok(name);
        }
    }
    unreachable!("a registry cannot contain every numeric suffix")
}

fn receipt_on(
    c: &Connection,
    operation_id: &str,
) -> rusqlite::Result<Option<(ProjectCreated, String)>> {
    c.query_row("SELECT director_id,lead_id,name,intent_digest FROM lightweight_creates WHERE operation_id=?1", [operation_id], |r| {
        Ok((ProjectCreated { director_id: AgentId(r.get(0)?), lead_id: AgentId(r.get(1)?), operation_id: operation_id.to_owned(), name: r.get(2)? }, r.get(3)?))
    }).optional()
}

fn replay_on(
    c: &Connection,
    p: &ProjectCreateParams,
    digest: &str,
) -> Write<Option<ProjectCreated>> {
    let Some((receipt, expected)) = receipt_on(c, &p.operation_id)? else {
        return Ok(None);
    };
    if receipt.director_id != p.director_id || expected != digest {
        return Err("project create operation belongs to a different intent".into());
    }
    Ok(Some(receipt))
}

fn intent_digest(p: &ProjectCreateParams) -> String {
    format!("{:x}", Sha256::digest(p.text.as_bytes()))
}

impl Registry {
    pub(crate) fn replayed_lightweight_create(
        &self,
        p: &ProjectCreateParams,
    ) -> Write<Option<ProjectCreated>> {
        let digest = intent_digest(p);
        self.transaction(|tx| replay_on(tx, p, &digest))
    }

    pub(crate) fn project_create_status(
        &self,
        p: ProjectCreateStatusParams,
    ) -> Result<Option<ProjectCreated>> {
        self.with(|c| {
            Ok(receipt_on(c, &p.operation_id)?
                .map(|(receipt, _)| receipt)
                .filter(|receipt| receipt.director_id == p.director_id))
        })
    }

    pub(crate) fn insert_lightweight_project(
        &self,
        p: &ProjectCreateParams,
        lead: &mut AgentRecord,
        intent: &LaunchIntent,
        max_depth: Option<u8>,
    ) -> Write<(ProjectCreated, bool)> {
        // Do not copy the owner prompt into operation metadata. It lives in
        // the normal queue/session; the digest only tests exact intent reuse.
        let digest = intent_digest(p);
        self.transaction(|tx| {
            if let Some(receipt) = replay_on(tx, p, &digest)? {
                return Ok((receipt, false));
            }
            let root = tx.query_row("SELECT * FROM agents WHERE id=?1", [&p.director_id.0], AgentRecord::from_row).optional()?;
            let root = root.filter(|a| a.is_root_director() && a.depth == 0)
                .ok_or("the selected director is no longer available; reopen the project draft from its director")?;
            if max_depth.is_some_and(|max| lead.depth > max) {
                return Err("maximum dispatch depth exceeded (a project lead requires depth 1)".into());
            }
            // Preserve the director's chosen native model, not a different
            // provider the restricted writer might choose after discovery is
            // turned off. Never query or wake the director for this hint.
            lead.spec.model = root.spec.model.or_else(|| {
                (root.lifecycle == demi_protocol::agent::Lifecycle::Running)
                    .then(|| self.reported_model(&root.id)).flatten()
                    .filter(|selection| selection.split_once('/').is_some_and(|(provider, model)|
                        !provider.is_empty() && !model.is_empty() && !selection.chars().any(|c| c.is_control() || c.is_whitespace())))
            }).or_else(|| lead.spec.model.take());
            lead.model.clone_from(&lead.spec.model);
            lead.spec.thinking = root.spec.thinking.or_else(|| lead.spec.thinking.take());
            let name = automatic_name(tx, &p.text)?;
            lead.name = name.clone();
            lead.spec.name = Some(name.clone());
            Self::insert_agent_on(tx, lead)?;
            Self::insert_admission_on(tx, &lead.id, None, Some(intent))?;
            tx.execute("INSERT INTO project_authority(lead_id,director_id,revision,held) VALUES(?1,?2,1,1)", params![lead.id.0, p.director_id.0])?;
            tx.execute("INSERT INTO lightweight_leads(lead_id,name_revision) VALUES(?1,1)", [&lead.id.0])?;
            tx.execute("INSERT INTO lightweight_creates(operation_id,director_id,lead_id,intent_digest,name) VALUES(?1,?2,?3,?4,?5)", params![p.operation_id, p.director_id.0, lead.id.0, digest, name])?;
            tx.execute("UPDATE meta SET value=?1 WHERE key='schema_version' AND value<>?1", [SCHEMA_VERSION])?;
            Ok((ProjectCreated { director_id: p.director_id.clone(), lead_id: lead.id.clone(), operation_id: p.operation_id.clone(), name }, true))
        })
    }

    pub(crate) fn rename_lightweight_project(
        &self,
        p: ProjectRenameParams,
    ) -> Write<ProjectRenamed> {
        let name = p.name.trim();
        if name.is_empty()
            || name.len() > MAX_NAME_BYTES
            || name.width() == 0
            || name.chars().any(name_char_disallowed)
        {
            return Err(format!(
                "project name must be a visible single line of at most {MAX_NAME_BYTES} bytes"
            )
            .into());
        }
        if full_id_label(name) {
            return Err("a project name cannot be a full agent ID".into());
        }
        self.transaction(|tx| {
            let (old_name, spec, mut revision): (String, String, i64) = tx.query_row(
                "SELECT lead.name,lead.spec,l.name_revision FROM lightweight_leads l
                 JOIN agents lead ON lead.id=l.lead_id JOIN agents root ON root.id=lead.parent_id
                 WHERE l.lead_id=?1 AND root.id=?2 AND root.parent_id IS NULL AND root.depth=0 AND root.role=?3",
                params![p.lead_id.0, p.director_id.0, to_json(&demi_protocol::agent::Role::Director)],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            ).optional()?.ok_or("lightweight project is unavailable in this director")?;
            if u64::try_from(revision).ok() != Some(p.expected_name_revision) { return Err("project name changed; reopen the rename editor".into()); }
            if name != old_name {
                if name_taken(tx, name)? { return Err("that name is already used by an agent".into()); }
                revision = revision.checked_add(1).ok_or("project name revision exhausted")?;
                let mut spec: demi_protocol::agent::SpawnSpec = from_json(&spec)?;
                spec.name = Some(name.to_owned());
                tx.execute("UPDATE agents SET name=?1,spec=?2,updated_at=?3 WHERE id=?4", params![name, to_json(&spec), now_epoch_ms(), p.lead_id.0])?;
                tx.execute("UPDATE lightweight_leads SET name_revision=?1 WHERE lead_id=?2", params![revision, p.lead_id.0])?;
            }
            Ok(ProjectRenamed { director_id: p.director_id, lead_id: p.lead_id, name: name.to_owned(), name_revision: u64::try_from(revision).map_err(|_| "invalid project name revision")? })
        })
    }

    /// Planning launch policy is tied to the durable lead, not to cwd, its
    /// display name, current owner/director handler or a supplied SpawnSpec.
    pub fn is_lightweight_lead(&self, id: &AgentId) -> Result<bool> {
        Ok(self.lightweight_name(id)?.is_some())
    }

    /// Return the mutable display name and its revision in one observation.
    pub(super) fn lightweight_name(&self, id: &AgentId) -> Result<Option<(String, u64)>> {
        let registration: Option<(String, Option<i64>, bool)> = self.with(|c| {
            c.query_row(
                "SELECT a.name, l.name_revision, cr.lead_id IS NOT NULL FROM agents a
                 LEFT JOIN lightweight_leads l ON l.lead_id=a.id
                 LEFT JOIN lightweight_creates cr ON cr.lead_id=a.id WHERE a.id=?1",
                [&id.0],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()
        })?;
        match registration {
            Some((name, Some(revision), true)) if revision > 0 => Ok(Some((name, revision as u64))),
            None | Some((_, None, false)) => Ok(None),
            _ => Err(
                "inconsistent lightweight lead registration; refusing to select a launch profile"
                    .into(),
            ),
        }
    }
}
