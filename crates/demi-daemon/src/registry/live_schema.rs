//! Additive live-handoff tables with a sticky downgrade fence, activated only
//! in the same transaction as the first durable live-handoff write.

use rusqlite::{Connection, OptionalExtension, params};

use super::{conversations, ctx, project_mcp};
use crate::util::Result;

pub(super) const SCHEMA_VERSION: &str = "9";
const ROTATION_KEY: &str = "live_conversation_rotations";

const TABLES: [(&str, &str); 2] = [
    (
        "project_live_work",
        "project_live_work(
            agent_id TEXT PRIMARY KEY NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
            lead_id TEXT NOT NULL,
            revision INTEGER NOT NULL,
            active INTEGER NOT NULL CHECK(active IN (0,1))
        )",
    ),
    (
        "project_private_requests",
        "project_private_requests(
            request_id TEXT PRIMARY KEY NOT NULL,
            lead_id TEXT NOT NULL
        )",
    ),
];

pub(super) fn install(c: &Connection) -> rusqlite::Result<()> {
    for (_, definition) in TABLES {
        c.execute(&format!("CREATE TABLE IF NOT EXISTS {definition}"), [])?;
    }
    Ok(())
}

// SQLite stores the original DDL (with CREATE TABLE normalized and IF NOT
// EXISTS removed). Verify the new ledger constraints without writing to it.
pub(super) fn ddl_matches(sql: &str, definition: &str) -> bool {
    fn normalize(sql: &str) -> Vec<String> {
        sql.replace('(', " ( ")
            .replace(')', " ) ")
            .replace(',', " , ")
            .split_ascii_whitespace()
            .map(str::to_ascii_uppercase)
            .collect()
    }
    normalize(sql) == normalize(&format!("CREATE TABLE {definition}"))
}

/// Returns the persisted rotation flag on schema 9; older versions still
/// encode rotation in their marker. Validate before WAL or additive DDL.
pub(super) fn check_schema(c: &Connection, activated: bool) -> Result<Option<bool>> {
    let rotation =
        rotation_state(c).map_err(ctx("incompatible registry schema: live rotation marker"))?;
    if rotation.is_some() != activated {
        return Err("incompatible registry schema: inconsistent live rotation marker".into());
    }
    let mut installed = 0;
    for (name, definition) in TABLES {
        let object: Option<(String, String)> = c
            .query_row(
                "SELECT type, sql FROM sqlite_schema WHERE name=?1 COLLATE NOCASE",
                [name],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(ctx("inspect live handoff schema"))?;
        if let Some((kind, sql)) = object {
            if kind != "table" || !ddl_matches(&sql, definition) {
                return Err(format!("incompatible registry schema: malformed {name}"));
            }
            installed += 1;
        }
    }
    if installed != TABLES.len() && (activated || installed != 0) {
        return Err("incompatible registry schema: missing live handoff ledger".into());
    }
    if installed == TABLES.len() {
        let (sql, problem) = if activated {
            (
                "SELECT EXISTS(SELECT 1 FROM project_live_work
                         WHERE typeof(agent_id)<>'text' OR typeof(lead_id)<>'text'
                            OR typeof(revision)<>'integer' OR revision<0
                            OR typeof(active)<>'integer' OR active NOT IN (0,1))
                     OR EXISTS(SELECT 1 FROM project_private_requests
                               WHERE typeof(request_id)<>'text' OR typeof(lead_id)<>'text')
                     OR EXISTS(SELECT 1 FROM pragma_foreign_key_check('project_live_work'))",
                "malformed live handoff records",
            )
        } else {
            (
                "SELECT EXISTS(SELECT 1 FROM project_live_work)
                     OR EXISTS(SELECT 1 FROM project_private_requests)",
                "live handoff records without activation",
            )
        };
        if c.query_row(sql, [], |r| r.get::<_, bool>(0))
            .map_err(ctx("inspect live handoff records"))?
        {
            return Err(format!("incompatible registry schema: {problem}"));
        }
    }
    if !activated && has_archived_receipt(c).map_err(ctx("inspect archived handoff receipts"))? {
        return Err(
            "incompatible registry schema: archived handoff receipt without activation".into(),
        );
    }
    Ok(rotation)
}

fn has_archived_receipt(c: &Connection) -> rusqlite::Result<bool> {
    // A schema 2 profile may still predate the additive authority tables.
    let has_transfers: bool = c.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='project_transfers')",
        [],
        |r| r.get(0),
    )?;
    if !has_transfers {
        return Ok(false);
    }
    c.query_row(
        "SELECT EXISTS(SELECT 1 FROM project_transfers WHERE
            CASE WHEN json_valid(receipt) THEN json_extract(receipt,'$.noteStatus')='archived' END)",
        [],
        |r| r.get(0),
    )
}

pub(super) fn rotation_state(c: &Connection) -> rusqlite::Result<Option<bool>> {
    c.query_row(
        "SELECT CASE value WHEN '0' THEN 0 WHEN '1' THEN 1 END FROM meta WHERE key=?1",
        [ROTATION_KEY],
        |r| r.get(0),
    )
    .optional()
}

pub(super) fn mark_rotated(c: &Connection) -> rusqlite::Result<()> {
    if c.execute(
        "UPDATE meta SET value='1' WHERE key=?1 AND value='0'",
        [ROTATION_KEY],
    )? != 1
    {
        return Err(rusqlite::Error::InvalidQuery);
    }
    Ok(())
}

pub(super) fn activate(c: &Connection) -> rusqlite::Result<()> {
    // The caller must roll this back with the corresponding handoff write.
    if c.is_autocommit() {
        return Err(rusqlite::Error::InvalidQuery);
    }
    let version: String = c.query_row(
        "SELECT value FROM meta WHERE key='schema_version'",
        [],
        |r| r.get(0),
    )?;
    if matches!(version.as_str(), SCHEMA_VERSION | project_mcp::VERSION) {
        return Ok(());
    }
    let rotated = matches!(
        version.as_str(),
        conversations::SCHEMA_VERSION | super::lightweight::REPOSITORY_ROTATION_SCHEMA_VERSION
    );
    c.execute(
        "INSERT INTO meta(key,value) VALUES(?1,?2)",
        params![ROTATION_KEY, if rotated { "1" } else { "0" }],
    )?;
    if c.execute(
        "UPDATE meta SET value=?1 WHERE key='schema_version'",
        [SCHEMA_VERSION],
    )? != 1
    {
        return Err(rusqlite::Error::InvalidQuery);
    }
    Ok(())
}

#[cfg(test)]
mod tests;
