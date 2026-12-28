//! Activation and rows for the explicit New project MCP ledger. The sticky
//! schema fence builds on v9's independent conversation rotation flag.

use demi_protocol::{ids::AgentId, project::ProjectMcpSelection};
use rusqlite::{Connection, OptionalExtension, Transaction, params};

use super::{Registry, ctx, from_json, live_schema, to_json};
use crate::util::Result;

// Version 10 is reserved for conversation branches; this build cannot read it.
pub(super) const VERSION: &str = "11";
const COUNT_KEY: &str = "project_mcp_receipt_count";
const DEFINITION: &str = "lightweight_create_mcp(
    operation_id TEXT PRIMARY KEY NOT NULL REFERENCES lightweight_creates(operation_id),
    global_source TEXT NOT NULL CHECK (global_source GLOB '/*'),
    selection TEXT NOT NULL CHECK (json_valid(selection) AND json_type(selection)='object')
)";

pub(super) fn install(c: &Connection) -> rusqlite::Result<()> {
    c.execute(&format!("CREATE TABLE IF NOT EXISTS {DEFINITION}"), [])?;
    Ok(())
}

/// A marker and its durable evidence must agree before any additive DDL.
/// A missing or damaged activated ledger cannot become a default launch.
pub(super) fn check_schema(c: &Connection, active: bool) -> Result<()> {
    let count: Option<String> = c
        .query_row("SELECT value FROM meta WHERE key=?1", [COUNT_KEY], |r| {
            r.get(0)
        })
        .optional()
        .map_err(ctx("inspect project MCP receipt count"))?;
    let expected = match (active, count) {
        (false, None) => 0,
        (true, Some(count)) => count
            .parse::<i64>()
            .ok()
            .filter(|count| *count > 0)
            .ok_or("incompatible registry schema: invalid project MCP receipt count")?,
        _ => {
            return Err(
                "incompatible registry schema: inconsistent project MCP receipt count".into(),
            );
        }
    };
    let object: Option<(String, String)> = c
        .query_row(
            "SELECT type, sql FROM sqlite_schema WHERE name='lightweight_create_mcp' COLLATE NOCASE",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(ctx("inspect project MCP ledger"))?;
    let Some((kind, ddl)) = object else {
        return if active {
            Err("incompatible registry schema: missing project MCP ledger".into())
        } else {
            Ok(())
        };
    };
    if kind != "table" || !live_schema::ddl_matches(&ddl, DEFINITION) {
        return Err("incompatible registry schema: malformed project MCP ledger".into());
    }
    // Receipts never expire, including after lead or director removal. A
    // count mismatch catches lost individual rows even in a mixed registry.
    let (actual, has_orphans): (i64, bool) = c
        .query_row(
            "SELECT (SELECT COUNT(*) FROM lightweight_create_mcp),
                    EXISTS(SELECT 1 FROM pragma_foreign_key_check('lightweight_create_mcp'))",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(ctx("inspect project MCP records"))?;
    if actual != expected || has_orphans {
        return Err("incompatible registry schema: inconsistent project MCP records".into());
    }
    Ok(())
}

/// Store the full typed identity, not effective defaults or any server
/// configuration bytes. Even an empty explicit selection has a receipt row.
pub(super) fn record(
    tx: &Transaction<'_>,
    operation: &str,
    global_source: &str,
    selection: &ProjectMcpSelection,
) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT INTO lightweight_create_mcp(operation_id,global_source,selection) VALUES(?1,?2,?3)",
        params![operation, global_source, to_json(selection)],
    )?;
    let marker: String = tx.query_row(
        "SELECT value FROM meta WHERE key='schema_version'",
        [],
        |r| r.get(0),
    )?;
    let updated = if marker == VERSION {
        tx.execute(
            "UPDATE meta SET value=CAST(value AS INTEGER)+1 WHERE key=?1",
            [COUNT_KEY],
        )?
    } else {
        live_schema::activate(tx)?;
        tx.execute("INSERT INTO meta(key,value) VALUES(?1,'1')", [COUNT_KEY])?;
        tx.execute(
            "UPDATE meta SET value=?1 WHERE key='schema_version' AND value=?2",
            [VERSION, live_schema::SCHEMA_VERSION],
        )?
    };
    if updated != 1 {
        return Err(rusqlite::Error::InvalidQuery);
    }
    Ok(())
}

impl Registry {
    /// Frozen exact choice for a currently registered lightweight lead. The
    /// historical create receipt alone cannot scope an agent or its children.
    pub(crate) fn project_mcp(
        &self,
        lead: &AgentId,
    ) -> Result<Option<(String, ProjectMcpSelection)>> {
        self.with(|c| {
            c.query_row(
                "SELECT m.global_source,m.selection FROM agents a JOIN lightweight_leads l ON l.lead_id=a.id
                 JOIN lightweight_creates c USING(lead_id)
                 JOIN lightweight_create_mcp m USING(operation_id) WHERE a.id=?1",
                [&lead.0],
                |r| Ok((r.get(0)?, from_json(&r.get::<_, String>(1)?)?)),
            )
            .optional()
        })
    }
}
