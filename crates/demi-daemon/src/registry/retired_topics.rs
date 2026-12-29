//! Frozen schema and query-time evidence for retired Topics. No application
//! path creates or completes submissions; the canonical transcript is elsewhere.

use demi_protocol::agent::Role;
use demi_protocol::chat::{ChatBlockKey, ChatBlockKind, HistoricalTopicBlock};
use demi_protocol::ids::AgentId;
use rusqlite::{Connection, params};

use super::{result_sources::live_root, to_json};

pub(super) const DDL: &str = "
CREATE TABLE IF NOT EXISTS project_topics(
  id TEXT PRIMARY KEY NOT NULL,
  director_id TEXT NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
  lead_id TEXT NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
  title TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS project_topics_lane ON project_topics(director_id, lead_id);
CREATE TABLE IF NOT EXISTS topic_submissions(
  operation_id TEXT PRIMARY KEY NOT NULL,
  topic_id TEXT NOT NULL REFERENCES project_topics(id) ON DELETE CASCADE,
  text TEXT NOT NULL, submitted_at INTEGER NOT NULL, state TEXT NOT NULL,
  session TEXT NOT NULL, launch INTEGER NOT NULL,
  opening_id TEXT, opening_cursor TEXT,
  reply_id TEXT REFERENCES turn_results(id) ON DELETE SET NULL);
CREATE INDEX IF NOT EXISTS topic_submissions_topic ON topic_submissions(topic_id);
CREATE INDEX IF NOT EXISTS topic_submissions_opening ON topic_submissions(opening_id)
  WHERE opening_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS topic_submissions_reply ON topic_submissions(reply_id)
  WHERE reply_id IS NOT NULL;
CREATE TABLE IF NOT EXISTS project_update_checkpoints(
  director_id TEXT NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
  lead_id TEXT NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
  delivery_id TEXT NOT NULL REFERENCES turn_results(id) ON DELETE CASCADE,
  PRIMARY KEY(director_id, lead_id));
";

const DIRECTOR_DDL: &str = "
CREATE TABLE IF NOT EXISTS director_topics(
  id TEXT PRIMARY KEY NOT NULL,
  director_id TEXT NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
  linked_lead_id TEXT REFERENCES agents(id) ON DELETE SET NULL,
  title TEXT NOT NULL, auto_title INTEGER NOT NULL);
CREATE INDEX IF NOT EXISTS director_topics_root ON director_topics(director_id);
CREATE INDEX IF NOT EXISTS director_topics_link ON director_topics(linked_lead_id);
CREATE TABLE IF NOT EXISTS director_topic_submissions(
  operation_id TEXT PRIMARY KEY NOT NULL,
  topic_id TEXT NOT NULL REFERENCES director_topics(id) ON DELETE CASCADE,
  text TEXT NOT NULL, submitted_at INTEGER NOT NULL, state TEXT NOT NULL,
  session TEXT NOT NULL, launch INTEGER NOT NULL, address_title TEXT NOT NULL,
  opening_id TEXT, opening_cursor TEXT,
  reply_id TEXT REFERENCES turn_results(id) ON DELETE SET NULL);
CREATE INDEX IF NOT EXISTS director_topic_submissions_topic ON director_topic_submissions(topic_id);
CREATE INDEX IF NOT EXISTS director_topic_submissions_opening ON director_topic_submissions(opening_id)
  WHERE opening_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS director_topic_submissions_reply ON director_topic_submissions(reply_id)
  WHERE reply_id IS NOT NULL;
";

const RETIRE_DIRECTOR: &str = "
    UPDATE director_topics SET archived=1, linked_lead_id=NULL
      WHERE director_id=OLD.id AND archived=0;
    UPDATE director_topics SET linked_lead_id=NULL WHERE linked_lead_id=OLD.id;";

const VIEWS: &str = "
CREATE VIEW IF NOT EXISTS active_desk_topics AS
  SELECT id,director_id,lead_id,NULL AS linked_lead_id,title FROM project_topics
  UNION ALL SELECT id,director_id,NULL,linked_lead_id,title FROM director_topics WHERE archived=0;
CREATE VIEW IF NOT EXISTS desk_topic_submissions AS
  SELECT s.operation_id,s.topic_id,s.session,s.launch,s.opening_id,s.opening_cursor,s.reply_id,t.lead_id
    FROM topic_submissions s JOIN project_topics t ON t.id=s.topic_id
  UNION ALL SELECT operation_id,topic_id,session,launch,opening_id,opening_cursor,reply_id,NULL
    FROM director_topic_submissions;
";

const RETIRE_PROJECT: &str = "
    DELETE FROM project_topics WHERE director_id=OLD.id OR lead_id=OLD.id;
    DELETE FROM project_update_checkpoints WHERE director_id=OLD.id OR lead_id=OLD.id;";

// Replacement and reparenting still retire lanes. A session change only
// preserves them when it is the exact transition recorded by the rotation
// transaction. This also leaves project Update cutoffs (not chat state) alone.
const ROTATION_EXCEPTION: &str = "AND NOT (
    NEW.conversation_generation = OLD.conversation_generation + 1 AND EXISTS (
        SELECT 1 FROM conversation_rotations WHERE agent_id=OLD.id
          AND generation=OLD.conversation_generation
          AND session=OLD.session_ref AND successor=NEW.session_ref
    ))";

fn retire_triggers(tx: &Connection, rotation_schema: bool) -> rusqlite::Result<()> {
    let (suffix, rotation_exception) = if rotation_schema {
        ("_v6", ROTATION_EXCEPTION)
    } else {
        ("", "")
    };
    for (lane, body) in [("project", RETIRE_PROJECT), ("director", RETIRE_DIRECTOR)] {
        tx.execute_batch(&format!(
            "CREATE TRIGGER IF NOT EXISTS retire_{lane}_topics{suffix}
              AFTER UPDATE OF parent_id, role, session_ref ON agents
              WHEN NEW.parent_id IS NOT OLD.parent_id OR NEW.role IS NOT OLD.role
                OR (NEW.session_ref IS NOT OLD.session_ref {rotation_exception})
              BEGIN {body} END;"
        ))?;
    }
    Ok(())
}

pub(super) fn migrate_rotation_fence(tx: &Connection) -> rusqlite::Result<()> {
    tx.execute_batch("DROP TRIGGER retire_project_topics; DROP TRIGGER retire_director_topics;")?;
    retire_triggers(tx, true)
}

pub(super) fn migrate(tx: &Connection, rotation_schema: bool) -> rusqlite::Result<()> {
    tx.execute_batch(DDL)?;
    tx.execute_batch(DIRECTOR_DDL)?;
    for (table, column, statement) in [
        (
            "project_topics",
            "auto_title",
            "ALTER TABLE project_topics ADD COLUMN auto_title INTEGER NOT NULL DEFAULT 0",
        ),
        (
            "topic_submissions",
            "address_title",
            "ALTER TABLE topic_submissions ADD COLUMN address_title TEXT",
        ),
        (
            "director_topics",
            "archived",
            "ALTER TABLE director_topics ADD COLUMN archived INTEGER NOT NULL DEFAULT 0;
             DROP TRIGGER IF EXISTS retire_director_topics;",
        ),
    ] {
        let present: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info(?1) WHERE name=?2)",
            params![table, column],
            |r| r.get(0),
        )?;
        if !present {
            tx.execute_batch(statement)?;
        }
    }
    tx.execute_batch(VIEWS)?;
    retire_triggers(tx, rotation_schema)
}

/// Bind the lookup to a live root and its exact session. Skip per-key checks
/// when the current conversation has no openings that could qualify.
pub(super) fn has_current_openings(c: &Connection, director: &AgentId) -> rusqlite::Result<bool> {
    c.prepare_cached(
        "SELECT EXISTS(
           SELECT 1 FROM agents a
           WHERE a.id=?1 AND a.parent_id IS NULL AND a.role=?2 AND (
             EXISTS(SELECT 1 FROM project_topics t JOIN topic_submissions s ON s.topic_id=t.id
                 WHERE t.director_id=a.id AND s.session=a.session_ref AND s.opening_cursor IS NOT NULL)
             OR EXISTS(SELECT 1 FROM director_topics t JOIN director_topic_submissions s ON s.topic_id=t.id
                 WHERE t.director_id=a.id AND t.archived=0 AND s.session=a.session_ref AND s.opening_cursor IS NOT NULL)
           )
         )",
    )?
    .query_row(params![director.0, to_json(&Role::Director)], |r| r.get(0))
}

/// Query-time proof, never a sticky transcript annotation. The caller has
/// verified a current root with openings in this transaction. Operation IDs
/// are unique within each origin's ledger, so pairing needs only the operation
/// and origin scope, not the retired topic ID or title.
pub(super) fn historical_block(
    c: &Connection,
    director: &AgentId,
    key: &ChatBlockKey,
) -> rusqlite::Result<Option<HistoricalTopicBlock>> {
    if !ChatBlockKey::valid_transcript_id(&key.id) {
        return Ok(None);
    }
    let (join, predicate) = match key.kind {
        ChatBlockKind::User => ("", "s.opening_id=?2"),
        ChatBlockKind::Assistant => (
            "JOIN turn_results r ON r.id=s.reply_id",
            "r.source_message_id=?2 AND r.worker_id=?1 AND s.launch=r.launch_n
             AND NOT EXISTS(SELECT 1 FROM turn_results reused
                 WHERE reused.worker_id=r.worker_id AND reused.source_message_id=r.source_message_id
                 AND reused.launch_n=r.launch_n AND reused.id<>r.id)",
        ),
        _ => return Ok(None),
    };
    // Keep legacy ambiguity across both origins, before filtering a stale
    // project origin: disagreement about a typed source is not a witness.
    let mut q = c.prepare_cached(&format!(
        "SELECT s.lead_id,s.operation_id FROM desk_topic_submissions s
         JOIN active_desk_topics t ON t.id=s.topic_id AND t.lead_id IS s.lead_id
         JOIN agents a ON a.id=t.director_id {join}
         WHERE t.director_id=?1 AND a.session_ref=s.session AND s.opening_cursor IS NOT NULL
           AND {predicate} LIMIT 2"
    ))?;
    let mut rows = q.query(params![director.0, key.id])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let lead_id = row.get::<_, Option<String>>(0)?.map(AgentId);
    let operation_id = row.get(1)?;
    if rows.next()?.is_some() {
        return Ok(None);
    }
    if let Some(lead) = &lead_id
        && live_root(c, lead)?.as_ref() != Some(director)
    {
        return Ok(None);
    }
    Ok(Some(HistoricalTopicBlock {
        key: key.clone(),
        director_id: director.clone(),
        lead_id,
        operation_id,
    }))
}

#[cfg(test)]
mod tests;
