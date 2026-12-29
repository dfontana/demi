//! Durable director conversation boundaries. A rotation is a single ledger
//! fact: it archives the previous session and receipts the exact operation.

use demi_protocol::conversation::{Conversation, FreshParams, FreshResult};

use super::*;

pub(super) const SCHEMA_VERSION: &str = "6";

const DDL: &str = "
ALTER TABLE agents ADD COLUMN conversation_generation INTEGER NOT NULL DEFAULT 0
  CHECK (conversation_generation BETWEEN 0 AND 4294967295);
CREATE TABLE conversation_rotations(
  agent_id TEXT NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
  generation INTEGER NOT NULL CHECK (generation BETWEEN 0 AND 4294967294),
  first_launch INTEGER NOT NULL CHECK (first_launch BETWEEN 1 AND 4294967295),
  last_launch INTEGER NOT NULL CHECK (last_launch BETWEEN first_launch - 1 AND 4294967294),
  settled_turn INTEGER NOT NULL CHECK (settled_turn BETWEEN 0 AND 4294967295),
  session TEXT NOT NULL,
  successor TEXT NOT NULL CHECK (successor <> session),
  archived_at INTEGER NOT NULL CHECK (archived_at >= 0),
  operation_id TEXT NOT NULL UNIQUE,
  agent_name TEXT NOT NULL,
  PRIMARY KEY (agent_id, generation), UNIQUE (agent_id, session));
";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Archive {
    pub generation: u32,
    pub session: SessionRef,
}

pub(super) fn check_schema(c: &Connection, migrated: bool) -> Result<()> {
    let (table, column, legacy_triggers, rotation_triggers): (bool, bool, u8, u8) = c
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='conversation_rotations'),
                    EXISTS(SELECT 1 FROM pragma_table_info('agents') WHERE name='conversation_generation'),
                    (SELECT COUNT(*) FROM sqlite_schema WHERE type='trigger'
                       AND name IN ('retire_project_topics','retire_director_topics')),
                    (SELECT COUNT(*) FROM sqlite_schema WHERE type='trigger'
                       AND name IN ('retire_project_topics_v6','retire_director_topics_v6'))",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .map_err(ctx("inspect conversation schema"))?;
    let coherent = if migrated {
        table && column && legacy_triggers == 0 && rotation_triggers == 2
    } else {
        !table && !column && rotation_triggers == 0
    };
    if !coherent {
        return Err(
            "incompatible registry schema: inconsistent conversation ledger or topic fences".into(),
        );
    }
    if migrated {
        c.prepare(
            "SELECT r.agent_id, r.generation, r.first_launch, r.last_launch, r.settled_turn,
                    r.session, r.successor, r.archived_at, r.operation_id, r.agent_name
               FROM conversation_rotations r LIMIT 0",
        )
        .map_err(ctx(
            "incompatible registry schema: missing conversation ledger fields",
        ))?;
        c.prepare(
            "SELECT p.lead_id, s.session, d.archived, h.session, cp.delivery_id
               FROM project_topics p CROSS JOIN topic_submissions s
               CROSS JOIN director_topics d CROSS JOIN director_topic_submissions h
               CROSS JOIN project_update_checkpoints cp LIMIT 0",
        )
        .map_err(ctx(
            "incompatible registry schema: missing retained topic or Update ledger",
        ))?;
        let broken_head = c
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM agents a
                 LEFT JOIN conversation_rotations r ON r.agent_id=a.id AND r.generation=(
                    SELECT MAX(t.generation) FROM conversation_rotations t WHERE t.agent_id=a.id
                 )
                 WHERE (a.conversation_generation<>0 OR r.agent_id IS NOT NULL)
                   AND (r.agent_id IS NULL OR a.conversation_generation<>r.generation+1
                        OR a.session_ref<>r.successor))",
                [],
                |r| r.get::<_, bool>(0),
            )
            .map_err(ctx("inspect conversation archive heads"))?;
        let broken_edge = c.query_row(
            "SELECT EXISTS(SELECT 1 FROM conversation_rotations r
                 LEFT JOIN agents a ON a.id=r.agent_id
                 LEFT JOIN conversation_rotations p ON p.agent_id=r.agent_id AND p.generation=r.generation-1
                 WHERE a.id IS NULL OR NOT (
                     (r.generation=0 AND r.first_launch=1) OR
                     (p.generation IS NOT NULL AND r.session=p.successor
                        AND r.first_launch=p.last_launch+1 AND r.settled_turn>=p.settled_turn)
                 ))",
            [], |r| r.get::<_, bool>(0),
        ).map_err(ctx("inspect conversation archive edges"))?;
        if broken_head || broken_edge {
            return Err(
                "incompatible registry schema: inconsistent conversation archive chain".into(),
            );
        }
    }
    Ok(())
}

/// Keep the ordinary latest-result projection in the active conversation.
/// Older profiles have no rotation ledger until their first committed reset.
pub(super) fn archived_through(c: &Connection, id: &AgentId) -> rusqlite::Result<Option<u32>> {
    if !migrated(c)? {
        return Ok(None);
    }
    c.query_row(
        "SELECT last_launch FROM conversation_rotations WHERE agent_id=?1
         ORDER BY generation DESC LIMIT 1",
        [&id.0],
        |row| row.get(0),
    )
    .optional()
}

fn migrated(c: &Connection) -> rusqlite::Result<bool> {
    let version: String = c.query_row(
        "SELECT value FROM meta WHERE key='schema_version'",
        [],
        |r| r.get(0),
    )?;
    match version.as_str() {
        SCHEMA_VERSION | lightweight::REPOSITORY_ROTATION_SCHEMA_VERSION => Ok(true),
        live_schema::SCHEMA_VERSION | project_mcp::VERSION => {
            live_schema::rotation_state(c)?.ok_or(rusqlite::Error::InvalidQuery)
        }
        _ => Ok(false),
    }
}

type Checked<T> = std::result::Result<T, TxError>;

fn validate_operation(id: &str) -> Checked<()> {
    if id.len() == 26
        && id.as_bytes()[0] <= b'7'
        && id
            .bytes()
            .all(|b| b"0123456789ABCDEFGHJKMNPQRSTVWXYZ".contains(&b))
    {
        Ok(())
    } else {
        Err("operation ID must be a canonical uppercase ULID".into())
    }
}

fn receipt_on(c: &Connection, p: &FreshParams, migrated: bool) -> Checked<Option<FreshResult>> {
    if !migrated {
        return Ok(None);
    }
    let receipt = c
        .query_row(
            "SELECT agent_id, agent_name, generation, first_launch, last_launch, settled_turn
           FROM conversation_rotations WHERE operation_id=?1",
            [&p.operation_id],
            |r| {
                Ok((
                    AgentId(r.get(0)?),
                    r.get::<_, String>(1)?,
                    Conversation {
                        generation: r.get(2)?,
                        first_launch: r.get(3)?,
                        launch: r.get(4)?,
                        turn: r.get(5)?,
                    },
                ))
            },
        )
        .optional()?;
    let Some((id, name, before)) = receipt else {
        return Ok(None);
    };
    if id != p.id || name != p.name || before != p.expected {
        return Err(
            "fresh conversation operation already belongs to a different confirmation".into(),
        );
    }
    let generation = before
        .generation
        .checked_add(1)
        .ok_or("conversation generation limit reached")?;
    // Launch status is reported separately by the actor. It is not a second
    // effect or a property of this immutable operation.
    Ok(Some(FreshResult {
        generation,
        startup_notice: None,
    }))
}

// Read the agent's lifetime launch/settlement counters even when its latest
// generation hasn't launched or settled. The boundary's empty range is valid.
fn conversation_on(c: &Connection, id: &AgentId, migrated: bool) -> Checked<Conversation> {
    let generation_col = if migrated {
        "conversation_generation"
    } else {
        "0"
    };
    let (generation, session): (u32, String) = c
        .prepare_cached(&format!(
            "SELECT {generation_col}, session_ref FROM agents WHERE id=?1",
        ))?
        .query_row([&id.0], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?
        .ok_or("agent is unavailable")?;
    let launch: u32 = c.query_row(
        "SELECT COALESCE(MAX(n), 0) FROM launches WHERE agent_id=?1",
        [&id.0],
        |r| r.get(0),
    )?;
    let turn = turn_results::settled_through(c, id)?;
    let last: Option<(u32, u32, u32, String)> = if migrated {
        c.query_row(
            "SELECT generation, last_launch, settled_turn, successor
               FROM conversation_rotations WHERE agent_id=?1 ORDER BY generation DESC LIMIT 1",
            [&id.0],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?
    } else {
        None
    };
    let first_launch = match last {
        None if generation == 0 => 1,
        Some((prior, last_launch, settled_turn, successor))
            if prior.checked_add(1) == Some(generation)
                && last_launch <= launch
                && settled_turn <= turn
                && successor == session =>
        {
            last_launch.checked_add(1).ok_or("launch limit reached")?
        }
        _ => return Err("inconsistent conversation archive for this agent".into()),
    };
    Ok(Conversation {
        generation,
        first_launch,
        launch,
        turn,
    })
}

fn check_on(
    c: &Connection,
    p: &FreshParams,
    old: &SessionRef,
    migrated: bool,
) -> Checked<AgentRecord> {
    let agent = c
        .query_row(
            "SELECT * FROM agents WHERE id=?1",
            [&p.id.0],
            AgentRecord::from_row,
        )
        .optional()?
        .ok_or("director is unavailable")?;
    if !agent.is_root_director()
        || agent.depth != 0
        || agent.harness != HarnessId::Pi
        || !matches!(agent.session_ref, SessionRef::Pi { .. })
    {
        return Err("fresh conversation is only available for a Pi director root".into());
    }
    if agent.name != p.name
        || agent.session_ref != *old
        || conversation_on(c, &p.id, migrated)? != p.expected
    {
        return Err("director conversation changed; review it again before starting fresh".into());
    }
    // A canceled first dispatch still owes its original task on Send or
    // Resume. It is intentionally reconstructed from spec, not held_prompts.
    if p.expected.launch == 0 && agent.spec.task.is_some() {
        return Err(
            "the director still has its original task pending; resolve it before starting fresh"
                .into(),
        );
    }
    if p.expected.generation == u32::MAX
        || p.expected.launch == u32::MAX
        || p.expected.turn == u32::MAX
    {
        return Err("director has reached its conversation, launch or turn limit".into());
    }
    // A dormant row can retain status/stop metadata from a dead writer.
    // This isn't exit evidence: the actor must still prove writer exit before
    // rotating, and the persisted work/lease checks below apply in every state.
    if (agent.lifecycle == Lifecycle::Running
        && (agent.stop_intent.is_some() || agent.run_status.is_starting_or_mid_turn()))
        || matches!(
            agent.lifecycle,
            Lifecycle::Queued | Lifecycle::Starting | Lifecycle::Attached
        )
    {
        return Err("finish the director's active work before starting fresh".into());
    }
    let lease: Option<crate::attach::Lease> = c
        .query_row(
            "SELECT payload FROM attach_leases WHERE agent_id=?1 ORDER BY rowid DESC LIMIT 1",
            [&p.id.0],
            |r| from_json(&r.get::<_, String>(0)?),
        )
        .optional()?;
    if lease.is_some_and(|lease| lease.active()) {
        return Err("close the director's attach lease before starting fresh".into());
    }
    if c.query_row(
        "SELECT EXISTS(SELECT 1 FROM admissions WHERE agent_id=?1 AND intent IS NOT NULL)
           OR EXISTS(SELECT 1 FROM held_prompts WHERE agent_id=?1)
           OR EXISTS(SELECT 1 FROM panel_intent WHERE agent_id=?1)
           OR EXISTS(SELECT 1 FROM requests WHERE agent_id=?1 AND state IN (?2,?3))
           OR EXISTS(SELECT 1 FROM project_transfers WHERE director_id=?1 AND note_state IN ('queued','attempting'))
           OR EXISTS(SELECT 1 FROM project_answer_notes WHERE director_id=?1 AND note_state IN ('queued','attempting'))",
        params![p.id.0, RequestState::Open, RequestState::Answering],
        |r| r.get::<_, bool>(0),
    )? {
        return Err("resolve the director's pending input, decisions or panel before starting fresh".into());
    }
    Ok(agent)
}

impl Registry {
    /// Also available for a retired director: actual removal, not retirement,
    /// ends its local history.
    pub(crate) fn conversation(&self, id: &AgentId) -> Result<Conversation> {
        self.with_tx(|tx| conversation_on(tx, id, migrated(tx)?))
    }

    pub(crate) fn archives(
        &self,
        id: &AgentId,
        before: Option<u32>,
        limit: usize,
    ) -> Result<Vec<Archive>> {
        let limit = i64::try_from(limit).map_err(ctx("invalid conversation archive limit"))?;
        self.with_tx(|tx| {
            let head = conversation_on(tx, id, migrated(tx)?)?;
            let before = before.unwrap_or(head.generation);
            if before > head.generation {
                return Err("conversation archive cursor is unavailable".into());
            }
            if head.generation == 0 {
                return Ok(Vec::new());
            }
            // The full chain was validated on open. Only this transaction
            // writes it; its current head is rechecked above.
            let mut q = tx.prepare(
                "SELECT generation, session FROM conversation_rotations
                   WHERE agent_id=?1 AND generation<?2 ORDER BY generation DESC LIMIT ?3",
            )?;
            Ok(q.query_map(params![id.0, before, limit], |r| {
                Ok(Archive {
                    generation: r.get(0)?,
                    session: from_json(&r.get::<_, String>(1)?)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?)
        })
    }

    pub(crate) fn fresh_receipt(&self, p: &FreshParams) -> Result<Option<FreshResult>> {
        self.with_tx(|tx| {
            validate_operation(&p.operation_id)?;
            receipt_on(tx, p, migrated(tx)?)
        })
    }

    fn check_live_input(&self, id: &AgentId) -> Checked<()> {
        if self
            .live
            .lock()
            .unwrap()
            .get(id)
            .is_some_and(|live| !live.queued.is_empty() || !live.compaction_queue.is_empty())
        {
            Err("resolve the director's queued input before starting fresh".into())
        } else {
            Ok(())
        }
    }

    /// Check refusals that can be resolved without shutting down a writer.
    /// The actor also checks transient state and proves exclusive access.
    pub(crate) fn check_fresh(&self, p: &FreshParams, old: &SessionRef) -> Result<()> {
        self.with_tx(|tx| {
            validate_operation(&p.operation_id)?;
            let upgraded = migrated(tx)?;
            if receipt_on(tx, p, upgraded)?.is_some() {
                return Err(
                    "fresh conversation operation is already committed; read its receipt".into(),
                );
            }
            check_on(tx, p, old, upgraded)?;
            self.check_live_input(&p.id)
        })
    }

    /// The caller has positively proved writer exit. Recheck durable fences
    /// and commit the new session, archive, exact receipt and downgrade fence
    /// together without replacing the agent row or replaying any work.
    pub(crate) fn rotate_conversation(
        &self,
        p: &FreshParams,
        old: &SessionRef,
        new: &SessionRef,
    ) -> Result<FreshResult> {
        let (result, committed) = self.with_tx(|tx| {
            validate_operation(&p.operation_id)?;
            let upgraded = migrated(tx)?;
            if let Some(result) = receipt_on(tx, p, upgraded)? {
                return Ok((result, false));
            }
            let agent = check_on(tx, p, old, upgraded)?;
            self.check_live_input(&p.id)?;
            if agent.lifecycle == Lifecycle::Running {
                return Err("the director's writer must exit before starting fresh".into());
            }
            if old == new || !matches!((old, new), (SessionRef::Pi { .. }, SessionRef::Pi { .. })) {
                return Err("fresh conversation requires a different Pi session".into());
            }
            let successor = to_json(new);
            if !upgraded {
                tx.execute_batch(DDL)?;
                retired_topics::migrate_rotation_fence(tx)?;
                if tx.execute(
                    "UPDATE meta SET value=CASE value WHEN ?1 THEN ?2 ELSE ?3 END
                       WHERE key='schema_version' AND value NOT IN (?4,?5)",
                    [lightweight::REPOSITORY_SCHEMA_VERSION, lightweight::REPOSITORY_ROTATION_SCHEMA_VERSION, SCHEMA_VERSION, live_schema::SCHEMA_VERSION, project_mcp::VERSION],
                )? == 0 {
                    live_schema::mark_rotated(tx)?;
                }
            }
            if tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM agents WHERE session_ref=?1
                    UNION ALL SELECT 1 FROM conversation_rotations WHERE session=?1)",
                [&successor], |r| r.get::<_, bool>(0),
            )? {
                return Err("fresh conversation session already belongs to a Demi conversation".into());
            }
            let before = p.expected;
            let time = now_epoch_ms();
            let recorded = tx.execute(
                "INSERT INTO conversation_rotations(agent_id,generation,first_launch,last_launch,settled_turn,
                 session,successor,archived_at,operation_id,agent_name)
                 SELECT id,?2,?3,?4,?5,session_ref,?6,?7,?8,name FROM agents WHERE id=?1",
                params![p.id.0, before.generation, before.first_launch, before.launch, before.turn,
                    successor, time, p.operation_id],
            )?;
            let generation = before.generation + 1;
            if recorded != 1 || tx.execute(
                "UPDATE agents SET conversation_generation=?2, session_ref=?3, lifecycle=?4, run_status=?5,
                   last_status_before_interrupt=NULL, usage=NULL, stop_intent=NULL, updated_at=?6 WHERE id=?1",
                params![p.id.0, generation, successor, to_json(&Lifecycle::Parked { auto: None }), to_json(&RunStatus::Idle), time],
            )? != 1 {
                return Err("could not commit the director conversation boundary".into());
            }
            Ok((FreshResult { generation, startup_notice: None }, true))
        })?;
        if committed {
            self.clear_live(&p.id);
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests;
