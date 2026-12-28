//! Durable lightweight lead identity; independent of branch authority.
use demi_protocol::{
    agent::McpSel,
    ids::AgentId,
    project::{
        ProjectCreateParams, ProjectCreateStatusParams, ProjectCreated, ProjectMcpSelection,
        ProjectRenameParams, ProjectRenamed,
    },
};
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};
use std::path::Path;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use super::{
    AgentRecord, Registry, TxError, from_json, now_epoch_ms, opt_json, project_mcp, to_json,
};
use crate::{
    admission::LaunchIntent,
    util::Result,
    workspace::{BoardStore, ProjectRepository},
};

#[cfg(test)]
mod tests;

pub(super) const SCHEMA_VERSION: &str = "4";
// Older daemons must not relaunch a configured lead without checking its
// exact model selection. Advance only when an override commits.
pub(super) const OPTIONS_SCHEMA_VERSION: &str = "5";
// Binding and rotation each keep the original registry readable by older
// daemons until their first use. Once used, never lower either fence.
pub(super) const REPOSITORY_SCHEMA_VERSION: &str = "7";
pub(super) const REPOSITORY_ROTATION_SCHEMA_VERSION: &str = "8";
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
-- Only explicit selections enter this additive ledger. The original digest
-- remains text-only for opening reserve/recovery and for v0.0.4 receipts.
CREATE TABLE IF NOT EXISTS lightweight_create_options(
    operation_id TEXT PRIMARY KEY NOT NULL REFERENCES lightweight_creates(operation_id),
    model TEXT,
    thinking TEXT,
    CHECK (model IS NOT NULL OR thinking IS NOT NULL)
);
CREATE TABLE IF NOT EXISTS lightweight_create_repositories(
    operation_id TEXT PRIMARY KEY NOT NULL REFERENCES lightweight_creates(operation_id),
    requested_source TEXT NOT NULL,
    source TEXT NOT NULL,
    store_root TEXT NOT NULL,
    device INTEGER NOT NULL,
    inode INTEGER NOT NULL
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

struct CreateReceipt {
    created: ProjectCreated,
    digest: String,
    model: Option<String>,
    thinking: Option<String>,
    requested_repository: Option<String>,
    mcp: Option<ProjectMcpSelection>,
}

fn receipt_on(c: &Connection, operation_id: &str) -> rusqlite::Result<Option<CreateReceipt>> {
    c.query_row(
        "SELECT c.director_id,c.lead_id,c.name,c.intent_digest,o.model,o.thinking,r.requested_source,m.selection
         FROM lightweight_creates c LEFT JOIN lightweight_create_options o USING(operation_id)
         LEFT JOIN lightweight_create_repositories r USING(operation_id)
         LEFT JOIN lightweight_create_mcp m USING(operation_id)
         WHERE c.operation_id=?1",
        [operation_id],
        |r| {
            Ok(CreateReceipt {
                created: ProjectCreated {
                    director_id: AgentId(r.get(0)?),
                    lead_id: AgentId(r.get(1)?),
                    operation_id: operation_id.to_owned(),
                    name: r.get(2)?,
                },
                digest: r.get(3)?,
                model: r.get(4)?,
                thinking: r.get(5)?,
                requested_repository: r.get(6)?,
                mcp: opt_json(r.get(7)?)?,
            })
        },
    )
    .optional()
}

fn replay_on(
    c: &Connection,
    p: &ProjectCreateParams,
    digest: &str,
) -> Write<Option<ProjectCreated>> {
    let Some(receipt) = receipt_on(c, &p.operation_id)? else {
        return Ok(None);
    };
    if receipt.created.director_id != p.director_id
        || receipt.digest != digest
        || receipt.model != p.model
        || receipt.thinking != p.thinking
        || receipt.requested_repository != p.repository
        || receipt.mcp != p.mcp
    {
        return Err("project create operation belongs to a different intent".into());
    }
    Ok(Some(receipt.created))
}

/// The same evidence identifies a queued opening and an exact create retry.
/// Keep historical text digests unchanged. The prefix cannot occur in a legacy
/// hex digest, even when a caption is itself serialized JSON.
pub(crate) fn opening_digest(
    text: &str,
    files: Option<&demi_protocol::attachment::ProjectAttachments>,
) -> String {
    match files {
        None => format!("{:x}", Sha256::digest(text.as_bytes())),
        Some(files) => {
            let intent = serde_json::to_vec(&(text, files)).expect("serializable project files");
            format!("files:{:x}", Sha256::digest(intent))
        }
    }
}

impl Registry {
    pub(crate) fn replayed_lightweight_create(
        &self,
        p: &ProjectCreateParams,
    ) -> Write<Option<ProjectCreated>> {
        let digest = opening_digest(&p.text, p.files.as_ref());
        self.transaction(|tx| replay_on(tx, p, &digest))
    }

    pub(crate) fn project_create_status(
        &self,
        p: ProjectCreateStatusParams,
    ) -> Result<Option<ProjectCreated>> {
        self.with(|c| {
            Ok(receipt_on(c, &p.operation_id)?
                .map(|receipt| receipt.created)
                .filter(|receipt| receipt.director_id == p.director_id))
        })
    }

    /// Look up the verified registration for a live lightweight lead only.
    /// The receipt keeps this evidence after removal, but cannot bind a
    /// nonexistent agent or mark an ordinary descendant as a lead.
    pub(crate) fn project_repository(&self, lead: &AgentId) -> Result<Option<ProjectRepository>> {
        self.with(|c| {
            c.query_row(
                "SELECT r.source,r.store_root,r.device,r.inode
                 FROM lightweight_leads l JOIN lightweight_creates c USING(lead_id)
                 JOIN lightweight_create_repositories r USING(operation_id) WHERE l.lead_id=?1",
                [&lead.0],
                |r| {
                    Ok(ProjectRepository {
                        source: r.get(0)?,
                        store: BoardStore {
                            root: r.get(1)?,
                            device: r.get(2)?,
                            inode: r.get(3)?,
                        },
                    })
                },
            )
            .optional()
        })
    }

    /// Missing means a legacy/default launch. A record indicates explicit
    /// options; its bool says whether an exact model must be confirmed. The
    /// distinction survives a refused writer generation and director drift.
    pub(crate) fn explicit_project_model_check(&self, lead: &AgentId) -> Result<Option<bool>> {
        self.with(|c| {
            c.query_row(
                "SELECT o.model IS NOT NULL FROM lightweight_creates c
                 JOIN lightweight_create_options o USING(operation_id) WHERE c.lead_id=?1",
                [&lead.0],
                |r| r.get(0),
            )
            .optional()
        })
    }

    /// Default the owner's local launch draft to the director's recorded or
    /// last reported model. This is metadata: never query or wake its writer.
    pub(crate) fn lightweight_default_model(&self, root: &AgentRecord) -> Option<String> {
        root.spec.model.clone().or_else(|| {
            (root.lifecycle == demi_protocol::agent::Lifecycle::Running)
                .then(|| self.reported_model(&root.id))
                .flatten()
                .filter(|s| {
                    s.split_once('/')
                        .is_some_and(|(p, m)| !p.is_empty() && !m.is_empty())
                        && !s.chars().any(|c| c.is_control() || c.is_whitespace())
                })
        })
    }

    /// Reuse exact registered tree membership and the daemon's last native
    /// reports. No model lookup, profile activation or session file scan.
    pub(crate) fn lightweight_model_hints(&self, root: &AgentRecord) -> Result<Vec<String>> {
        use demi_protocol::project::valid_project_model;
        let candidates: Vec<AgentRecord> = self.with(|c| {
            let mut stmt = c.prepare(
                "WITH RECURSIVE branch(id) AS (
                    SELECT ?1 UNION SELECT agents.id FROM agents JOIN branch ON agents.parent_id=branch.id
                 ) SELECT agents.* FROM agents JOIN branch USING(id) ORDER BY agents.created_at DESC, agents.id",
            )?;
            stmt.query_map([&root.id.0], AgentRecord::from_row)?.collect()
        })?;
        let mut unique = std::collections::BTreeSet::new();
        Ok(candidates
            .into_iter()
            .filter(|a| a.harness == root.harness)
            .flat_map(|a| [self.reported_model(&a.id), a.model, a.spec.model])
            .flatten()
            .filter(|model| valid_project_model(model) && unique.insert(model.clone()))
            .take(128)
            .collect())
    }

    #[cfg(test)]
    pub(crate) fn insert_lightweight_project(
        &self,
        p: &ProjectCreateParams,
        lead: &mut AgentRecord,
        intent: &LaunchIntent,
        max_depth: Option<u8>,
        repository: Option<&ProjectRepository>,
    ) -> Write<(ProjectCreated, bool)> {
        self.insert_scoped_lightweight_project(
            p,
            lead,
            intent,
            max_depth,
            repository,
            Path::new("/test/pi-agent/mcp.json"),
        )
    }

    pub(crate) fn insert_scoped_lightweight_project(
        &self,
        p: &ProjectCreateParams,
        lead: &mut AgentRecord,
        intent: &LaunchIntent,
        max_depth: Option<u8>,
        repository: Option<&ProjectRepository>,
        global_source: &Path,
    ) -> Write<(ProjectCreated, bool)> {
        // Do not copy the owner prompt into operation metadata. It lives in
        // the normal queue/session; the digest only tests exact intent reuse.
        let digest = opening_digest(&p.text, p.files.as_ref());
        self.transaction(|tx| {
            if let Some(receipt) = replay_on(tx, p, &digest)? {
                return Ok((receipt, false));
            }
            if p.repository.is_some() != repository.is_some() {
                return Err("project repository has no matching verified source".into());
            }
            let root = tx.query_row("SELECT * FROM agents WHERE id=?1", [&p.director_id.0], AgentRecord::from_row).optional()?;
            let root = root.filter(|a| a.is_root_director() && a.depth == 0)
                .ok_or("the selected director is no longer available; reopen the project draft from its director")?;
            if max_depth.is_some_and(|max| lead.depth > max) {
                return Err("maximum dispatch depth exceeded (a project lead requires depth 1)".into());
            }
            lead.spec.model = p.model.clone().or_else(|| self.lightweight_default_model(&root))
                .or_else(|| lead.spec.model.take());
            lead.model.clone_from(&lead.spec.model);
            lead.spec.thinking = p.thinking.clone().or(root.spec.thinking)
                .or_else(|| lead.spec.thinking.take());
            lead.spec.mcp = if p.mcp.is_some() {
                // The exact selection is supplied from the ledger at launch;
                // descendants inherit a compatible provider's snapshot, not
                // stale names from the project seed or its director.
                Some(McpSel::Inherit)
            } else {
                root.spec.mcp.or_else(|| lead.spec.mcp.take())
            };
            let name = automatic_name(tx, &p.text)?;
            lead.name = name.clone();
            lead.spec.name = Some(name.clone());
            Self::insert_agent_on(tx, lead)?;
            Self::insert_admission_on(tx, &lead.id, None, Some(intent))?;
            tx.execute("INSERT INTO project_authority(lead_id,director_id,revision,held) VALUES(?1,?2,1,1)", params![lead.id.0, p.director_id.0])?;
            tx.execute("INSERT INTO lightweight_leads(lead_id,name_revision) VALUES(?1,1)", [&lead.id.0])?;
            tx.execute("INSERT INTO lightweight_creates(operation_id,director_id,lead_id,intent_digest,name) VALUES(?1,?2,?3,?4,?5)", params![p.operation_id, p.director_id.0, lead.id.0, digest, name])?;
            if p.model.is_some() || p.thinking.is_some() {
                tx.execute("INSERT INTO lightweight_create_options(operation_id,model,thinking) VALUES(?1,?2,?3)", params![p.operation_id, p.model, p.thinking])?;
            }
            if let Some(repo) = repository {
                tx.execute(
                    "INSERT INTO lightweight_create_repositories(operation_id,requested_source,source,store_root,device,inode)
                    VALUES(?1,?2,?3,?4,?5,?6)",
                    params![p.operation_id, p.repository, repo.source, repo.store.root, repo.store.device, repo.store.inode],
                )?;
                tx.execute(
                    "UPDATE meta SET value=CASE value WHEN ?1 THEN ?2 ELSE ?3 END
                     WHERE key='schema_version' AND value NOT IN (?2,?3,?4,?5)",
                    [super::conversations::SCHEMA_VERSION, REPOSITORY_ROTATION_SCHEMA_VERSION, REPOSITORY_SCHEMA_VERSION, super::live_schema::SCHEMA_VERSION, project_mcp::VERSION],
                )?;
            } else if p.model.is_some() || p.thinking.is_some() {
                tx.execute("UPDATE meta SET value=?1 WHERE key='schema_version' AND value IN (?2,?3,?4)", params![OPTIONS_SCHEMA_VERSION, super::SCHEMA_VERSION, super::authority::SCHEMA_VERSION, SCHEMA_VERSION])?;
            } else {
                tx.execute("UPDATE meta SET value=?1 WHERE key='schema_version' AND value IN (?2,?3)", params![SCHEMA_VERSION, super::SCHEMA_VERSION, super::authority::SCHEMA_VERSION])?;
            }
            if let Some(selection) = &p.mcp {
                let global_source = global_source.to_str()
                    .filter(|_| global_source.is_absolute())
                    .ok_or("project MCP global filename must be absolute UTF-8")?;
                project_mcp::record(tx, &p.operation_id, global_source, selection)?;
            }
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
            _ => Err("inconsistent workspace-free project registration".into()),
        }
    }
}
