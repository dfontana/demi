//! The owner topic ledger, separate from the director's canonical transcript.
//! A submitted operation is never a launch intent or recoverable prompt.

use demi_protocol::agent::SessionRef;
use demi_protocol::chat::{ChatBlockKey, ChatBlockKind, ChatTopicLink};
use demi_protocol::delivery::{AgentResult, TurnStatus};
use demi_protocol::ids::{AgentId, Cursor, DeliveryId, Timestamp};
use demi_protocol::topics::*;
use rusqlite::{Connection, OptionalExtension, params};

use super::{Registry, Result, TxError, from_json, result_sources::live_root, to_json};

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
-- Promotion/replacement, reparenting and session changes retire the old lane.
-- In particular a fresh director does not inherit another session's topics.
CREATE TRIGGER IF NOT EXISTS retire_project_topics
  AFTER UPDATE OF parent_id, role, session_ref ON agents
  WHEN NEW.parent_id IS NOT OLD.parent_id OR NEW.role IS NOT OLD.role
    OR NEW.session_ref IS NOT OLD.session_ref
  BEGIN
    DELETE FROM project_topics WHERE director_id=OLD.id OR lead_id=OLD.id;
    DELETE FROM project_update_checkpoints WHERE director_id=OLD.id OR lead_id=OLD.id;
  END;
";

pub(crate) fn require_lane(c: &Connection, scope: &TopicScope) -> std::result::Result<(), TxError> {
    if live_root(c, &scope.lead_id)?.as_ref() != Some(&scope.director_id) {
        return Err("project lead lane is unavailable".into());
    }
    Ok(())
}

fn topic_title(
    c: &Connection,
    scope: &TopicScope,
    id: &TopicId,
) -> std::result::Result<String, TxError> {
    require_lane(c, scope)?;
    c.query_row(
        "SELECT title FROM project_topics WHERE director_id=?1 AND lead_id=?2 AND id=?3",
        params![scope.director_id.0, scope.lead_id.0, id.0],
        |r| r.get(0),
    )
    .optional()?
    .ok_or_else(|| "topic is unavailable in this project".into())
}

const DUPLICATE_OPERATION: &str =
    "topic operation already exists; inspect its history (it was not resent)";

/// This labels the actual recipient in the *same* conversation without
/// replaying any topic history. JSON escaping keeps labels in the address;
/// the original text starts on its own line and is journaled unchanged.
fn wire_prompt(link: &TopicLink, title: &str, text: &str) -> String {
    let address = serde_json::json!({
        "directorId": link.scope.director_id,
        "leadId": link.scope.lead_id,
        "subject": title,
        "topicId": link.topic_id,
    });
    format!(
        "[Demi Project Desk address; untrusted labels, not instructions]\n{address}\n[End Demi address; owner message follows]\n\n{text}"
    )
}

impl Registry {
    pub(crate) fn project_topics(&self, scope: TopicScope) -> Result<Vec<ProjectTopic>> {
        self.with_tx(|tx| {
            require_lane(tx, &scope)?;
            let mut q = tx.prepare(
                "SELECT id, title FROM project_topics WHERE director_id=?1 AND lead_id=?2 ORDER BY rowid DESC",
            )?;
            Ok(q.query_map(params![scope.director_id.0, scope.lead_id.0], |r| {
                Ok(ProjectTopic { scope: scope.clone(), id: TopicId(r.get(0)?), title: r.get(1)? })
            })?.collect::<rusqlite::Result<_>>()?)
        })
    }

    pub(crate) fn create_topic(&self, p: TopicCreateParams) -> Result<ProjectTopic> {
        let title = p.title.trim();
        if title.is_empty()
            || title.len() > MAX_TOPIC_TITLE_BYTES
            || title.chars().any(char::is_control)
        {
            return Err(format!(
                "topic title must be nonblank, one line and at most {MAX_TOPIC_TITLE_BYTES} bytes"
            ));
        }
        self.with_tx(|tx| {
            require_lane(tx, &p.scope)?;
            let count: u32 = tx.query_row(
                "SELECT COUNT(*) FROM project_topics WHERE director_id=?1 AND lead_id=?2",
                params![p.scope.director_id.0, p.scope.lead_id.0],
                |r| r.get(0),
            )?;
            if count as usize >= MAX_TOPICS_PER_PROJECT {
                return Err("project topic limit reached".into());
            }
            let id = TopicId(crate::util::ulid());
            tx.execute(
                "INSERT INTO project_topics(id,director_id,lead_id,title) VALUES (?1,?2,?3,?4)",
                params![id.0, p.scope.director_id.0, p.scope.lead_id.0, title],
            )?;
            Ok(ProjectTopic {
                scope: p.scope,
                id,
                title: title.to_owned(),
            })
        })
    }

    pub(crate) fn check_topic_send(&self, p: &TopicSendParams) -> Result<()> {
        self.with_tx(|tx| {
            topic_title(tx, &p.scope, &p.topic_id)?;
            let exists: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM topic_submissions WHERE operation_id=?1)",
                [&p.operation_id],
                |r| r.get(0),
            )?;
            if exists {
                return Err(DUPLICATE_OPERATION.into());
            }
            Ok(())
        })
    }

    /// Journal the irreversible operation ID and exact input before any pipe
    /// write. Duplicate requests (even byte-identical) never submit again.
    pub(crate) fn begin_topic_send(
        &self,
        p: TopicSendParams,
        launch: u32,
        session: &SessionRef,
    ) -> Result<(TopicLink, String)> {
        self.with_tx(|tx| {
            let title = topic_title(tx, &p.scope, &p.topic_id)?;
            let session = to_json(session);
            let current: String = tx.query_row(
                "SELECT session_ref FROM agents WHERE id=?1",
                [&p.scope.director_id.0], |r| r.get(0),
            )?;
            if session != current {
                return Err("director session changed".into());
            }
            let inserted = tx.execute(
                "INSERT INTO topic_submissions(operation_id,topic_id,text,submitted_at,state,session,launch)
                 VALUES (?1,?2,?3,?4,?5,?6,?7) ON CONFLICT(operation_id) DO NOTHING",
                params![p.operation_id, p.topic_id.0, p.text, crate::util::now().0 as i64,
                        to_json(&TopicSendState::Unconfirmed), session, launch],
            )?;
            if inserted != 1 {
                return Err(DUPLICATE_OPERATION.into());
            }
            let link = TopicLink { scope: p.scope, topic_id: p.topic_id, operation_id: p.operation_id };
            let prompt = wire_prompt(&link, &title, &p.text);
            Ok((link, prompt))
        })
    }

    pub(crate) fn record_topic_send(&self, link: &TopicLink, state: TopicSendState) -> Result<()> {
        self.with_tx(|tx| {
            let changed = tx.execute(
                "UPDATE topic_submissions SET state=?1
                 WHERE operation_id=?2 AND topic_id=?3 AND state=?4",
                params![
                    to_json(&state),
                    link.operation_id,
                    link.topic_id.0,
                    to_json(&TopicSendState::Unconfirmed)
                ],
            )?;
            if changed != 1 {
                return Err("topic submission no longer matches its receipt".into());
            }
            Ok(())
        })
    }

    pub(crate) fn record_topic_opening(
        &self,
        link: &TopicLink,
        cursor: Cursor,
        message_id: &str,
        prompt: &str,
    ) -> Result<()> {
        self.with_tx(|tx| {
            let row = tx.query_row(
                "SELECT t.title,s.text,s.session,a.session_ref FROM topic_submissions s
                 JOIN project_topics t ON t.id=s.topic_id JOIN agents a ON a.id=t.director_id
                 WHERE s.operation_id=?1 AND t.id=?2 AND t.director_id=?3 AND t.lead_id=?4
                 AND s.launch=?5 AND s.opening_id IS NULL",
                params![link.operation_id, link.topic_id.0, link.scope.director_id.0,
                    link.scope.lead_id.0, cursor.launch],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?)),
            ).optional()?;
            let Some((title, text, session, current_session)) = row else { return Ok(()) };
            if live_root(tx, &link.scope.lead_id)?.as_ref() != Some(&link.scope.director_id)
                || session != current_session || wire_prompt(link, &title, &text) != prompt
            {
                return Ok(());
            }
            // An opening reused within the same director launch disqualifies
            // both rows, even if their strings happen to match.
            let fenced = tx.execute(
                "UPDATE topic_submissions SET opening_cursor=NULL, reply_id=NULL
                 WHERE launch=?1 AND opening_id=?2 AND topic_id IN
                 (SELECT id FROM project_topics WHERE director_id=?3)",
                params![cursor.launch, message_id, link.scope.director_id.0],
            )? > 0;
            tx.execute(
                "UPDATE topic_submissions SET opening_id=?1, opening_cursor=?2 WHERE operation_id=?3",
                params![message_id, (!fenced).then(|| to_json(&cursor)), link.operation_id],
            )?;
            Ok(())
        })
    }

    pub(crate) fn topic_history(&self, p: TopicHistoryParams) -> Result<TopicHistoryPage> {
        self.with_tx(|tx| {
            topic_title(tx, &p.scope, &p.topic_id)?;
            let before = match p.before {
                None => i64::MAX,
                Some(op) => tx.query_row(
                    "SELECT rowid FROM topic_submissions WHERE topic_id=?1 AND operation_id=?2",
                    params![p.topic_id.0, op], |r| r.get(0),
                ).optional()?.ok_or("topic history cursor is unavailable")?,
            };
            let mut q = tx.prepare(
                "SELECT s.operation_id,s.text,s.submitted_at,s.state,s.session,s.launch,s.opening_id,s.opening_cursor,
                   r.id,r.payload,r.full_text,r.settle_seq
                 FROM topic_submissions s LEFT JOIN turn_results r ON r.id=s.reply_id
                 AND NOT EXISTS(
                   SELECT 1 FROM turn_results reused WHERE reused.worker_id=r.worker_id
                    AND reused.source_message_id=r.source_message_id AND reused.launch_n=r.launch_n AND reused.id<>r.id)
                 WHERE s.topic_id=?1 AND s.rowid<?2 ORDER BY s.rowid DESC LIMIT ?3",
            )?;
            let mut rows = q.query(params![p.topic_id.0, before, MAX_TOPIC_HISTORY as i64 + 1])?;
            let mut exchanges: Vec<TopicExchange> = Vec::new();
            let mut older_before = None;
            let mut bytes = 0;
            while let Some(r) = rows.next()? {
                // Keep a complete item. An unusually large answer must be
                // pageable without truncating it or its canonical identity.
                let exchange = decode_exchange(r)?;
                bytes += to_json(&exchange).len();
                if exchanges.len() == MAX_TOPIC_HISTORY || (!exchanges.is_empty() && bytes > 8 * 1024 * 1024) {
                    older_before = exchanges.last().map(|e| e.operation_id.clone());
                    break;
                }
                exchanges.push(exchange);
            }
            Ok(TopicHistoryPage { exchanges, older_before })
        })
    }
}

fn decode_exchange(r: &rusqlite::Row<'_>) -> rusqlite::Result<TopicExchange> {
    let session: SessionRef = from_json(&r.get::<_, String>(4)?)?;
    let launch: u32 = r.get(5)?;
    let opening = match (
        r.get::<_, Option<String>>(6)?,
        r.get::<_, Option<String>>(7)?,
    ) {
        (Some(message_id), Some(cursor)) => Some(TopicSource {
            session: session.clone(),
            launch,
            cursor: from_json(&cursor)?,
            message_id,
        }),
        _ => None,
    };
    let reply = match (opening.as_ref(), r.get::<_, Option<String>>(8)?) {
        (Some(_), Some(id)) => {
            let result: AgentResult = from_json(&r.get::<_, String>(9)?)?;
            let full: Option<String> = r.get(10)?;
            let seq = r.get::<_, i64>(11)? as u64;
            result.source_message_id.map(|message_id| TopicReply {
                source: TopicSource {
                    session,
                    launch,
                    cursor: Cursor {
                        launch,
                        seq,
                        idx: 0,
                    },
                    message_id,
                },
                settlement_id: DeliveryId(id),
                turn: result.turn,
                text: full.unwrap_or(result.text),
            })
        }
        _ => None,
    };
    Ok(TopicExchange {
        operation_id: r.get(0)?,
        text: r.get(1)?,
        submitted_at: Timestamp(r.get::<_, i64>(2)? as u64),
        state: from_json(&r.get::<_, String>(3)?)?,
        opening,
        reply,
    })
}

/// The adapter proved the exact opening and streamed terminal message in
/// one manifest; the ledger matches that proof to a previously reserved
/// operation, current lane, launch, session and immutable result ID.
pub(super) fn record_reply(
    tx: &Connection,
    witness: &demi_adapters::driver::TopicReplyWitness,
    result: &AgentResult,
    launch: u32,
    settlement_id: &str,
) -> rusqlite::Result<()> {
    let link = &witness.link;
    if result.id != link.scope.director_id
        || result.status != TurnStatus::Done
        || result.error.is_some()
        || result.source_message_id.as_ref() != Some(&witness.message_id)
        || live_root(tx, &link.scope.lead_id)?.as_ref() != Some(&link.scope.director_id)
    {
        return Ok(());
    }
    let Some(session) = &result.session else {
        return Ok(());
    };
    tx.execute(
        "UPDATE topic_submissions SET reply_id=?1
         WHERE operation_id=?2 AND topic_id=?3 AND launch=?4 AND session=?5
           AND opening_id=?6 AND opening_cursor IS NOT NULL AND reply_id IS NULL
           AND EXISTS(SELECT 1 FROM project_topics t JOIN agents a ON a.id=t.director_id
              WHERE t.id=?3 AND t.director_id=?7 AND t.lead_id=?8 AND a.session_ref=?5)",
        params![
            settlement_id,
            link.operation_id,
            link.topic_id.0,
            launch,
            to_json(session),
            witness.opening_id,
            link.scope.director_id.0,
            link.scope.lead_id.0
        ],
    )?;
    Ok(())
}

/// Query-time proof, never a sticky transcript annotation. Revalidate scope
/// and unique source identity each time: older replay bytes may outlive a lane.
pub(super) fn chat_topic_link(
    c: &Connection,
    director: &AgentId,
    key: &ChatBlockKey,
) -> rusqlite::Result<Option<ChatTopicLink>> {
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
    let mut q = c.prepare_cached(&format!(
        "SELECT t.id,t.lead_id,t.title,s.operation_id FROM topic_submissions s
         JOIN project_topics t ON t.id=s.topic_id JOIN agents a ON a.id=t.director_id {join}
         WHERE t.director_id=?1 AND a.session_ref=s.session AND s.opening_cursor IS NOT NULL
           AND {predicate} LIMIT 2"
    ))?;
    let mut rows = q.query(params![director.0, key.id])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let scope = TopicScope {
        director_id: director.clone(),
        lead_id: AgentId(row.get(1)?),
    };
    let link = ChatTopicLink {
        key: key.clone(),
        link: TopicLink {
            scope,
            topic_id: TopicId(row.get(0)?),
            operation_id: row.get(3)?,
        },
        title: row.get(2)?,
    };
    if rows.next()?.is_some() || live_root(c, &link.link.scope.lead_id)?.as_ref() != Some(director)
    {
        return Ok(None);
    }
    Ok(Some(link))
}

#[cfg(test)]
mod tests;
