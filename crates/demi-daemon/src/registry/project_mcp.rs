//! Activation and rows for the explicit New project MCP ledger. The sticky
//! schema fence builds on v9's independent conversation rotation flag.

use demi_protocol::{ids::AgentId, project::ProjectMcpSelection};
use rusqlite::{Connection, OptionalExtension, Transaction, params};

use super::{Registry, TxError, ctx, from_json, live_schema, to_json};
use crate::{mcp::valid_project_receipt, util::Result};

pub(super) const VERSION: &str = "10";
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

// A different, incompatible registry 10 requires this table. Its earlier
// registries could also contain precisely this unused additive definition.
// Recognize it only for disambiguation; never install it or migrate its data.
pub(super) const PREDECESSOR: &str = "conversation_branches(
  agent_id TEXT NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
  ordinal INTEGER NOT NULL CHECK(ordinal BETWEEN 1 AND 4294967295),
  launch INTEGER NOT NULL CHECK(launch BETWEEN 1 AND 4294967295),
  job TEXT UNIQUE, settled INTEGER NOT NULL CHECK(settled IN (0,1)),
  raw_leaf TEXT, live_only INTEGER NOT NULL DEFAULT 0 CHECK(live_only IN (0,1)),
  changed_path INTEGER NOT NULL DEFAULT 1 CHECK(changed_path IN (0,1)),
  PRIMARY KEY(agent_id,ordinal))";

/// Only the exact standalone table and SQLite's implicit indexes are known.
/// DROP TABLE would also drop attached objects and could strand a view,
/// foreign key or trigger elsewhere. Conservatively refuse textual references.
fn standalone_table(c: &Connection, name: &str, definition: &str) -> Result<bool> {
    let (present, unexpected): (bool, bool) = c
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?1),
                    EXISTS(SELECT 1 FROM sqlite_schema WHERE sql IS NOT NULL
                       AND (name=?1 COLLATE NOCASE OR tbl_name=?1 COLLATE NOCASE
                            OR instr(lower(sql),?1)>0)
                       AND NOT (type='table' AND name=?1 AND sql=?2))",
            params![name, format!("CREATE TABLE {definition}")],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(ctx("inspect registry schema objects"))?;
    if unexpected {
        return Err(format!(
            "incompatible registry schema: unexpected definition or dependency for {name}"
        ));
    }
    Ok(present)
}

fn unused_predecessor(c: &Connection, active: bool) -> Result<bool> {
    let present = standalone_table(c, "conversation_branches", PREDECESSOR)?;
    let has_panel: bool = c
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='panel_intent' COLLATE NOCASE)",
            [],
            |r| r.get(0),
        )
        .map_err(ctx("inspect panel ledger"))?;
    let occupied = present
        && c.query_row(
            "SELECT EXISTS(SELECT 1 FROM main.conversation_branches)",
            [],
            |r| r.get::<_, bool>(0),
        )
        .map_err(ctx("inspect predecessor ledger"))?;
    let unresolved = has_panel
        && c.query_row(
            "SELECT EXISTS(SELECT 1 FROM main.panel_intent WHERE job GLOB 'tree-*')",
            [],
            |r| r.get::<_, bool>(0),
        )
        .map_err(ctx("inspect outstanding panel operations"))?;
    if (present && active) || occupied || unresolved {
        return Err(
            "incompatible registry schema: conflicting conversation ledger or pending operation"
                .into(),
        );
    }
    Ok(present)
}

/// A marker and its durable evidence must agree before any additive DDL.
/// A missing or damaged activated ledger cannot become a default launch.
pub(super) fn check_schema(c: &Connection, active: bool) -> Result<()> {
    unused_predecessor(c, active)?;
    check_ledger(c, active)
}

fn check_ledger(c: &Connection, active: bool) -> Result<()> {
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
            .filter(|n| *n > 0 && n.to_string() == count)
            .ok_or("incompatible registry schema: invalid project MCP receipt count")?,
        _ => {
            return Err(
                "incompatible registry schema: inconsistent project MCP receipt count".into(),
            );
        }
    };
    if !standalone_table(c, "lightweight_create_mcp", DEFINITION)? {
        return if active {
            Err("incompatible registry schema: missing project MCP ledger".into())
        } else {
            Ok(())
        };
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
    // SQLite GLOB and json_valid can also accept blobs. Read the same
    // concrete TEXT types required by replay and Resume, not coerced values.
    let mut stmt = c
        .prepare("SELECT global_source,selection FROM lightweight_create_mcp")
        .map_err(ctx("inspect project MCP selections"))?;
    let records = stmt
        .query_map([], |r| {
            let source = r.get::<_, String>(0)?;
            let selection = from_json(&r.get::<_, String>(1)?)?;
            Ok(valid_project_receipt(&source, &selection))
        })
        .map_err(ctx("inspect project MCP selections"))?;
    for record in records {
        if !matches!(record, Ok(true)) {
            return Err(
                "incompatible registry schema: invalid project MCP selection or source".into(),
            );
        }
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
) -> std::result::Result<(), TxError> {
    let marker: String = tx.query_row(
        "SELECT value FROM meta WHERE key='schema_version'",
        [],
        |r| r.get(0),
    )?;
    if !valid_project_receipt(global_source, selection) {
        return Err("invalid project MCP selection or source".into());
    }
    if !super::supported_schema(&marker) {
        return Err("incompatible registry schema: unexpected activation marker".into());
    }
    // This transaction already holds the write lock for the create receipt.
    // Do not rely on any emptiness or object checks performed at open time.
    let retire = unused_predecessor(tx, marker == VERSION)?;
    if marker != VERSION {
        check_ledger(tx, false)?;
        if retire {
            tx.execute("DROP TABLE main.conversation_branches", [])?;
        }
    }
    tx.execute(
        "INSERT INTO lightweight_create_mcp(operation_id,global_source,selection) VALUES(?1,?2,?3)",
        params![operation, global_source, to_json(selection)],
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
        return Err(rusqlite::Error::InvalidQuery.into());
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
