//! Director-scoped Desk RPC storage. Project origins continue to live in
//! the v1 lane; mutable associations only live on director-origin rows.

use sha2::{Digest, Sha256};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use super::*;

pub(super) const TABLES: &str = "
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

pub(super) const VIEWS_AND_FENCE: &str = "
CREATE TRIGGER IF NOT EXISTS retire_director_topics
  AFTER UPDATE OF parent_id, role, session_ref ON agents
  WHEN NEW.parent_id IS NOT OLD.parent_id OR NEW.role IS NOT OLD.role
    OR NEW.session_ref IS NOT OLD.session_ref
  BEGIN
    UPDATE director_topics SET archived=1, linked_lead_id=NULL
      WHERE director_id=OLD.id AND archived=0;
    UPDATE director_topics SET linked_lead_id=NULL WHERE linked_lead_id=OLD.id;
  END;
CREATE VIEW IF NOT EXISTS desk_topics AS
  SELECT id,director_id,lead_id,NULL AS linked_lead_id,title FROM project_topics
  UNION ALL SELECT id,director_id,NULL,linked_lead_id,title FROM director_topics;
CREATE VIEW IF NOT EXISTS active_desk_topics AS
  SELECT id,director_id,lead_id,NULL AS linked_lead_id,title FROM project_topics
  UNION ALL SELECT id,director_id,NULL,linked_lead_id,title FROM director_topics WHERE archived=0;
CREATE VIEW IF NOT EXISTS desk_topic_submissions AS
  SELECT s.operation_id,s.topic_id,s.session,s.launch,s.opening_id,s.opening_cursor,s.reply_id,t.lead_id
    FROM topic_submissions s JOIN project_topics t ON t.id=s.topic_id
  UNION ALL SELECT operation_id,topic_id,session,launch,opening_id,opening_cursor,reply_id,NULL
    FROM director_topic_submissions;
";

const MAX_DIRECTOR_ORIGIN_TOPICS: usize = 128;

fn session_guard(director: &AgentId, session: &str) -> String {
    // Length-delimited serialization prevents identical concatenations. The
    // guard is an equality fence, not a capability or a secret.
    format!("{:x}", Sha256::digest(to_json(&(director, session))))
}

fn decode_topic(director: &AgentId, r: &rusqlite::Row<'_>) -> rusqlite::Result<DirectorTopic> {
    Ok(DirectorTopic {
        director_id: director.clone(),
        id: TopicId(r.get(0)?),
        origin: match r.get::<_, Option<String>>(1)? {
            Some(lead) => TopicOrigin::Project {
                lead_id: AgentId(lead),
            },
            None => TopicOrigin::Director,
        },
        linked_lead_id: r.get::<_, Option<String>>(2)?.map(AgentId),
        title: r.get(3)?,
    })
}

fn find_topic(
    c: &Connection,
    director: &AgentId,
    id: &TopicId,
) -> std::result::Result<Option<DirectorTopic>, TxError> {
    let topic = c.query_row(
        "SELECT id,lead_id,linked_lead_id,title FROM active_desk_topics WHERE id=?1 AND director_id=?2",
        params![id.0, director.0],
        |r| decode_topic(director, r),
    ).optional()?;
    topic.map(|topic| verify_topic(c, topic)).transpose()
}

fn verify_topic(
    c: &Connection,
    mut topic: DirectorTopic,
) -> std::result::Result<DirectorTopic, TxError> {
    if let TopicOrigin::Project { lead_id } = &topic.origin {
        if live_root(c, lead_id)?.as_ref() != Some(&topic.director_id) {
            return Err("project lead lane is unavailable".into());
        }
    } else if let Some(lead_id) = &topic.linked_lead_id
        && live_root(c, lead_id)?.as_ref() != Some(&topic.director_id)
    {
        // Ignore a stale association even before a cleanup write; the topic
        // and its independent evidence are still readable.
        topic.linked_lead_id = None;
    }
    Ok(topic)
}

fn topic_ledger(origin: &TopicOrigin) -> Ledger {
    match origin {
        TopicOrigin::Project { .. } => Ledger::Project,
        TopicOrigin::Director => Ledger::Director,
    }
}

pub(super) fn first_title(text: &str) -> String {
    // Derive only presentation text. The real owner text stays byte-exact.
    for line in text.split(['\n', '\r', '\u{2028}', '\u{2029}']) {
        let clean = line
            .split(|c: char| c.is_control() || c.is_whitespace())
            .filter(|word| !word.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        let width = clean.width();
        if width == 0 {
            continue;
        }
        if clean.len() <= MAX_TOPIC_TITLE_BYTES && width <= MAX_AUTO_TOPIC_TITLE_COLUMNS {
            return clean;
        }
        // Reserve the ellipsis in both budgets. A long combining/emoji
        // cluster may exhaust bytes without reaching the column limit.
        let mut end = 0;
        let mut cols = 0;
        let mut word_end = None;
        for (offset, grapheme) in clean.grapheme_indices(true) {
            let next = offset + grapheme.len();
            let next_cols = cols + grapheme.width();
            if next + '…'.len_utf8() > MAX_TOPIC_TITLE_BYTES
                || next_cols + 1 > MAX_AUTO_TOPIC_TITLE_COLUMNS
            {
                break;
            }
            if grapheme == " " && cols >= MAX_AUTO_TOPIC_TITLE_COLUMNS / 2 {
                word_end = Some(offset);
            }
            end = next;
            cols = next_cols;
        }
        let visible = clean[..word_end.unwrap_or(end)].trim_end();
        return if visible.width() == 0 {
            "Discussion…".into()
        } else {
            format!("{visible}…")
        };
    }
    "Discussion".into()
}

fn send_target(
    c: &Connection,
    p: &DirectorTopicSendParams,
    session: &str,
) -> std::result::Result<Option<DirectorTopic>, TxError> {
    require_fresh_operation(c, &p.operation_id)?;
    if let Some(start) = &p.create {
        if start.session_guard != session_guard(&p.director_id, session) {
            return Err("director session changed; reopen the topic editor".into());
        }
        if let TopicOrigin::Project { lead_id } = &start.origin {
            if live_root(c, lead_id)?.as_ref() != Some(&p.director_id) {
                return Err("project lead lane is unavailable".into());
            }
            require_discussion_lead(c, lead_id)?;
        }
    }
    if let Some(topic) = find_topic(c, &p.director_id, &p.topic_id)? {
        if p.create
            .as_ref()
            .is_some_and(|start| start.origin != topic.origin)
        {
            return Err("topic origin changed".into());
        }
        if let TopicOrigin::Project { lead_id } = &topic.origin {
            require_discussion_lead(c, lead_id)?;
        }
        return Ok(Some(topic));
    }
    if p.create.is_none() {
        return Err("topic is unavailable in this director".into());
    }
    let exists: bool = c.query_row(
        "SELECT EXISTS(SELECT 1 FROM desk_topics WHERE id=?1)",
        [&p.topic_id.0],
        |r| r.get(0),
    )?;
    if exists {
        return Err("topic ID is already in use".into());
    }
    Ok(None)
}

fn start_topic(
    c: &Connection,
    p: &DirectorTopicSendParams,
) -> std::result::Result<DirectorTopic, TxError> {
    let start = p.create.as_ref().ok_or("topic no longer exists")?;
    let title = first_title(&p.text);
    match &start.origin {
        TopicOrigin::Director => {
            let count: u32 = c.query_row(
                "SELECT COUNT(*) FROM director_topics WHERE director_id=?1 AND archived=0",
                [&p.director_id.0],
                |r| r.get(0),
            )?;
            if count as usize >= MAX_DIRECTOR_ORIGIN_TOPICS {
                return Err("director topic limit reached".into());
            }
            c.execute(
                "INSERT INTO director_topics(id,director_id,title,auto_title) VALUES(?1,?2,?3,1)",
                params![p.topic_id.0, p.director_id.0, title],
            )?;
        }
        TopicOrigin::Project { lead_id } => {
            let count: u32 = c.query_row(
                "SELECT COUNT(*) FROM project_topics WHERE director_id=?1 AND lead_id=?2",
                params![p.director_id.0, lead_id.0],
                |r| r.get(0),
            )?;
            if count as usize >= MAX_TOPICS_PER_PROJECT {
                return Err("project topic limit reached".into());
            }
            c.execute(
                "INSERT INTO project_topics(id,director_id,lead_id,title,auto_title) VALUES(?1,?2,?3,?4,1)",
                params![p.topic_id.0, p.director_id.0, lead_id.0, title],
            )?;
        }
    }
    Ok(DirectorTopic {
        director_id: p.director_id.clone(),
        id: p.topic_id.clone(),
        origin: start.origin.clone(),
        title,
        linked_lead_id: None,
    })
}

impl Registry {
    pub(crate) fn director_topics(&self, p: DirectorTopicsParams) -> Result<DirectorTopicsPage> {
        self.with_tx(|tx| {
            let session = director_session(tx, &p.director_id)?.ok_or("director is unavailable")?;
            let mut q = tx.prepare_cached(
                "SELECT id,lead_id,linked_lead_id,title FROM active_desk_topics WHERE director_id=?1 ORDER BY id DESC",
            )?;
            let mut topics = Vec::new();
            let rows = q.query_map([&p.director_id.0], |r| decode_topic(&p.director_id, r))?;
            for row in rows {
                let topic = row?;
                if let TopicOrigin::Project { lead_id } = &topic.origin
                    && live_root(tx, lead_id)?.as_ref() != Some(&p.director_id)
                {
                    continue;
                }
                topics.push(verify_topic(tx, topic)?);
            }
            Ok(DirectorTopicsPage { topics, session_guard: session_guard(&p.director_id, &session) })
        })
    }

    pub(crate) fn director_topic_history(
        &self,
        p: DirectorTopicHistoryParams,
    ) -> Result<TopicHistoryPage> {
        self.with_tx(|tx| {
            if director_session(tx, &p.director_id)?.is_some()
                && let Some(topic) = find_topic(tx, &p.director_id, &p.topic_id)?
            {
                return history(tx, topic_ledger(&topic.origin), &p.topic_id, p.before);
            }
            // The owner can inspect a lost receipt by its original exact
            // address. Archived rows are not discoverable from the new Desk.
            let archived: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM director_topics WHERE id=?1 AND director_id=?2 AND archived=1)",
                params![p.topic_id.0, p.director_id.0],
                |r| r.get(0),
            )?;
            if !archived {
                return Err("topic is unavailable in this director".into());
            }
            history(tx, Ledger::Director, &p.topic_id, p.before)
        })
    }

    /// Only project-origin discussions are writable on the current RPC.
    /// Check old receipts first, so a retry can still be diagnosed by the
    /// original exact operation ID, never submitted to the writer again.
    pub(crate) fn check_writable_desk_send(
        &self,
        p: &DirectorTopicSendParams,
    ) -> std::result::Result<(), TxError> {
        self.transaction(|tx| {
            require_fresh_operation(tx, &p.operation_id)?;
            let origin = find_topic(tx, &p.director_id, &p.topic_id)?
                .map(|topic| topic.origin)
                .or_else(|| p.create.as_ref().map(|start| start.origin.clone()));
            match origin {
                Some(TopicOrigin::Director) => {
                    Err("director discussions are read-only; use New project to start work".into())
                }
                Some(TopicOrigin::Project { lead_id }) => require_discussion_lead(tx, &lead_id),
                None => Ok(()),
            }
        })
    }

    pub(crate) fn check_director_topic_send(&self, p: &DirectorTopicSendParams) -> Result<()> {
        self.with_tx(|tx| {
            let session = director_session(tx, &p.director_id)?.ok_or("director is unavailable")?;
            send_target(tx, p, &session)?;
            Ok(())
        })
    }

    pub(crate) fn begin_director_topic_send(
        &self,
        p: DirectorTopicSendParams,
        launch: u32,
        actor_session: &SessionRef,
    ) -> Result<(TopicLinkV2, String)> {
        self.with_tx(|tx| {
            let session = director_session(tx, &p.director_id)?.ok_or("director is unavailable")?;
            if session != to_json(actor_session) {
                return Err("director session changed".into());
            }
            let topic = match send_target(tx, &p, &session)? {
                Some(topic) => topic,
                None => start_topic(tx, &p)?,
            };
            let link = TopicLinkV2 {
                scope: TopicScopeV2 {
                    director_id: p.director_id,
                    lead_id: match topic.origin {
                        TopicOrigin::Director => None,
                        TopicOrigin::Project { lead_id } => Some(lead_id),
                    },
                },
                topic_id: p.topic_id,
                operation_id: p.operation_id,
            };
            let title = title_for_send(tx, &link, topic.title, &p.text)?;
            reserve(tx, &link, launch, &session, &title, &p.text)?;
            Ok((link.clone(), wire_prompt(&link, &title, &p.text)))
        })
    }

    pub(crate) fn rename_director_topic_on_desk(
        &self,
        p: DirectorTopicRenameParams,
    ) -> std::result::Result<DirectorTopic, TxError> {
        self.rename_topic(p, true)
    }

    #[cfg(test)]
    pub(crate) fn rename_director_topic(
        &self,
        p: DirectorTopicRenameParams,
    ) -> std::result::Result<DirectorTopic, TxError> {
        self.rename_topic(p, false)
    }

    fn rename_topic(
        &self,
        p: DirectorTopicRenameParams,
        project_only: bool,
    ) -> std::result::Result<DirectorTopic, TxError> {
        let title = p.title.trim();
        if title.is_empty()
            || title.len() > MAX_TOPIC_TITLE_BYTES
            || title
                .chars()
                .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
        {
            return Err(format!(
                "topic title must be nonblank, one line and at most {MAX_TOPIC_TITLE_BYTES} bytes"
            )
            .into());
        }
        self.transaction(|tx| {
            director_session(tx, &p.director_id)?.ok_or("director is unavailable")?;
            let mut topic = find_topic(tx, &p.director_id, &p.topic_id)?.ok_or("topic is unavailable in this director")?;
            if project_only {
                match &topic.origin {
                    TopicOrigin::Director => return Err("director discussions are read-only".into()),
                    TopicOrigin::Project { lead_id } => require_discussion_lead(tx, lead_id)?,
                }
            }
            if p.expected_title != topic.title {
                return Err("topic title changed; reopen the rename editor".into());
            }
            let ledger = topic_ledger(&topic.origin);
            // Rows written by a v1 daemon used the previously immutable topic
            // title. Seal those historical addresses before changing it.
            if let Ledger::Project = ledger {
                tx.execute("UPDATE topic_submissions SET address_title=?1 WHERE topic_id=?2 AND address_title IS NULL", params![topic.title, topic.id.0])?;
            }
            tx.execute(&format!("UPDATE {} SET title=?1,auto_title=0 WHERE id=?2", ledger.topics()), params![title, topic.id.0])?;
            topic.title = title.to_owned();
            Ok(topic)
        })
    }

    // Historical fixtures exercise the old writer and then verify that
    // current owner readers keep its exact association and history.
    #[cfg(test)]
    pub(crate) fn link_director_topic(
        &self,
        p: DirectorTopicLinkParams,
    ) -> std::result::Result<DirectorTopic, TxError> {
        self.transaction(|tx| {
            director_session(tx, &p.director_id)?.ok_or("director is unavailable")?;
            let mut topic = find_topic(tx, &p.director_id, &p.topic_id)?
                .ok_or("topic is unavailable in this director")?;
            if topic.origin != TopicOrigin::Director {
                return Err("project-origin topics do not change their project".into());
            }
            if p.expected_lead_id != topic.linked_lead_id {
                return Err("topic association changed; inspect it before linking".into());
            }
            if let Some(lead) = &p.lead_id
                && live_root(tx, lead)?.as_ref() != Some(&p.director_id)
            {
                return Err("project lead lane is unavailable".into());
            }
            tx.execute(
                "UPDATE director_topics SET linked_lead_id=?1 WHERE id=?2",
                params![p.lead_id.as_ref().map(|id| &id.0), topic.id.0],
            )?;
            topic.linked_lead_id = p.lead_id;
            Ok(topic)
        })
    }
}
