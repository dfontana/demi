//! Pull-only board storage. Parent boards keep their original agent ID keys;
//! daemon-issued `repo:` keys occupy a disjoint namespace in the same tables.
mod repos;
pub(super) use repos::REPO_DDL;
use repos::Scope;

use std::collections::HashSet;
use std::fmt;

use demi_protocol::board::{
    BoardAgent, BoardDraft, BoardPage, BoardPost, BoardPostParams, BoardPostReceipt,
    BoardThreadPage, BoardThreadParams, BoardThreadSummary, BoardThreadsParams, BoardTopic, PostId,
    RepoPostParams, RepoPostReceipt, RepoThreadParams, RepoThreadSummary, RepoThreadsParams,
    ThreadId,
};
use demi_protocol::ids::{AgentId, Timestamp};
use rusqlite::{OptionalExtension, Row, Transaction, params};

use super::Registry;

const UNAVAILABLE: &str = "board unavailable";
const READ_ONLY: &str = "owner access is read-only";
const DEFAULT_PAGE_SIZE: u32 = 20;
const MAX_PAGE_SIZE: u32 = 50;

/// Store errors are deliberately safe to map across the RPC boundary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BoardError {
    InvalidParams(String),
    Refused(String),
    Internal,
}

impl fmt::Display for BoardError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidParams(message) | Self::Refused(message) => f.write_str(message),
            Self::Internal => f.write_str("board storage failed"),
        }
    }
}

impl std::error::Error for BoardError {}

type BoardResult<T> = std::result::Result<T, BoardError>;

/// Tables are additive to schema 1. Posts retain immutable author/mention
/// snapshots and have no foreign key to `agents`, so removing a participant
/// does not erase contributions in another agent's board.
pub(super) const DDL: &str = r#"
CREATE TABLE IF NOT EXISTS board_threads (
  seq INTEGER PRIMARY KEY AUTOINCREMENT,
  parent_id TEXT NOT NULL,
  thread_id TEXT NOT NULL,
  topic TEXT NOT NULL,
  title TEXT NOT NULL,
  root_post_id TEXT NOT NULL,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL,
  reply_count INTEGER NOT NULL CHECK (reply_count BETWEEN 0 AND 4294967295),
  UNIQUE(parent_id, thread_id)
);
CREATE INDEX IF NOT EXISTS board_threads_parent_creation
  ON board_threads(parent_id, seq DESC);

CREATE TABLE IF NOT EXISTS board_posts (
  seq INTEGER PRIMARY KEY AUTOINCREMENT,
  parent_id TEXT NOT NULL,
  thread_id TEXT NOT NULL,
  post_id TEXT NOT NULL,
  client_key TEXT NOT NULL,
  author_id TEXT NOT NULL,
  author_name TEXT NOT NULL,
  body TEXT NOT NULL,
  mentions_snapshot TEXT NOT NULL,
  created_at INTEGER NOT NULL,
  UNIQUE(parent_id, post_id),
  UNIQUE(parent_id, author_id, client_key)
);
CREATE INDEX IF NOT EXISTS board_posts_thread_order
  ON board_posts(parent_id, thread_id, seq);
"#;

#[derive(Debug)]
struct ThreadData {
    thread_id: String,
    topic: String,
    title: String,
    root_post_id: String,
    created_at: i64,
    updated_at: i64,
    reply_count: i64,
}

impl ThreadData {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            thread_id: row.get(0)?,
            topic: row.get(1)?,
            title: row.get(2)?,
            root_post_id: row.get(3)?,
            created_at: row.get(4)?,
            updated_at: row.get(5)?,
            reply_count: row.get(6)?,
        })
    }

    fn validate(&self) -> BoardResult<()> {
        topic_from_db(&self.topic)?;
        timestamp_from_db(self.created_at)?;
        timestamp_from_db(self.updated_at)?;
        u32::try_from(self.reply_count).map_err(|_| BoardError::Internal)?;
        Ok(())
    }

    fn summary(&self) -> BoardResult<RepoThreadSummary> {
        Ok(RepoThreadSummary {
            thread_id: ThreadId(self.thread_id.clone()),
            topic: topic_from_db(&self.topic)?,
            title: self.title.clone(),
            created_at: timestamp_from_db(self.created_at)?,
            updated_at: timestamp_from_db(self.updated_at)?,
            reply_count: u32::try_from(self.reply_count).map_err(|_| BoardError::Internal)?,
        })
    }
}

#[derive(Debug)]
struct PostData {
    post_id: String,
    author_id: String,
    author_name: String,
    body: String,
    mentions: String,
    created_at: i64,
}

impl PostData {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            post_id: row.get(0)?,
            author_id: row.get(1)?,
            author_name: row.get(2)?,
            body: row.get(3)?,
            mentions: row.get(4)?,
            created_at: row.get(5)?,
        })
    }

    fn decode(self) -> BoardResult<BoardPost> {
        let mentions = serde_json::from_str(&self.mentions).map_err(|_| BoardError::Internal)?;
        Ok(BoardPost {
            post_id: PostId(self.post_id),
            author: BoardAgent {
                id: AgentId(self.author_id),
                name: self.author_name,
            },
            body: self.body,
            mentions,
            created_at: timestamp_from_db(self.created_at)?,
        })
    }
}

#[derive(Debug)]
struct DuplicatePost {
    thread_id: String,
    post_id: String,
    body: String,
    mentions: String,
    root_post_id: String,
    topic: String,
    title: String,
}

#[derive(Debug)]
enum NormalizedDraft {
    Root {
        topic: BoardTopic,
        title: String,
        body: String,
        mention_ids: Vec<AgentId>,
    },
    Reply {
        thread_id: ThreadId,
        body: String,
        mention_ids: Vec<AgentId>,
    },
}

impl Registry {
    pub(crate) fn boards_threads(
        &self,
        caller: Option<&AgentId>,
        params: BoardThreadsParams,
    ) -> BoardResult<BoardPage<BoardThreadSummary>> {
        let page = self.threads(
            caller,
            Scope::Parent(&params.parent_id),
            params.after,
            params.limit,
        )?;
        Ok(BoardPage {
            items: page
                .items
                .into_iter()
                .map(|s| parent_summary(&params.parent_id, s))
                .collect(),
            next: page.next,
        })
    }

    pub(crate) fn repo_threads(
        &self,
        caller: Option<&AgentId>,
        p: RepoThreadsParams,
    ) -> BoardResult<BoardPage<RepoThreadSummary>> {
        self.threads(caller, Scope::Repo(&p.repo_id), p.after, p.limit)
    }

    fn threads(
        &self,
        caller: Option<&AgentId>,
        scope: Scope<'_>,
        after: Option<String>,
        limit: Option<u32>,
    ) -> BoardResult<BoardPage<RepoThreadSummary>> {
        with_transaction(self, |tx| {
            scope.check_access(tx, caller, false)?;
            let key = scope.key();
            let limit = page_limit(limit)?;
            let after = match after.as_deref() {
                Some(anchor) => {
                    let seq: Option<i64> = db(tx
                        .query_row(
                            "SELECT seq FROM board_threads
                             WHERE parent_id = ?1 AND thread_id = ?2",
                            params![key, anchor],
                            |row| row.get(0),
                        )
                        .optional())?;
                    Some(seq.ok_or_else(unavailable)?)
                }
                None => None,
            };
            let mut statement = db(tx.prepare(
                "SELECT thread_id, topic, title, root_post_id, created_at,
                        updated_at, reply_count
                 FROM board_threads
                 WHERE parent_id = ?1 AND (?2 IS NULL OR seq < ?2)
                 ORDER BY seq DESC LIMIT ?3",
            ))?;
            let rows =
                db(statement.query_map(params![key, after, limit + 1], ThreadData::from_row))?;
            let mut rows = db(rows.collect::<rusqlite::Result<Vec<_>>>())?;
            drop(statement);
            for row in &rows {
                row.validate()?;
            }
            let has_more = rows.len() > limit as usize;
            if has_more {
                rows.truncate(limit as usize);
            }
            let next = if has_more {
                Some(rows.last().ok_or(BoardError::Internal)?.thread_id.clone())
            } else {
                None
            };
            let items = rows
                .iter()
                .map(ThreadData::summary)
                .collect::<BoardResult<Vec<_>>>()?;
            Ok(BoardPage { items, next })
        })
    }

    pub(crate) fn boards_thread(
        &self,
        caller: Option<&AgentId>,
        params: BoardThreadParams,
    ) -> BoardResult<BoardThreadPage> {
        let page = self.thread(
            caller,
            Scope::Parent(&params.parent_id),
            &params.thread_id,
            params.after,
            params.limit,
        )?;
        Ok(BoardThreadPage {
            thread: parent_summary(&params.parent_id, page.thread),
            root: page.root,
            replies: page.replies,
        })
    }

    pub(crate) fn repo_thread(
        &self,
        caller: Option<&AgentId>,
        p: RepoThreadParams,
    ) -> BoardResult<BoardThreadPage<RepoThreadSummary>> {
        self.thread(
            caller,
            Scope::Repo(&p.repo_id),
            &p.thread_id,
            p.after,
            p.limit,
        )
    }

    fn thread(
        &self,
        caller: Option<&AgentId>,
        scope: Scope<'_>,
        thread_id: &ThreadId,
        after: Option<String>,
        limit: Option<u32>,
    ) -> BoardResult<BoardThreadPage<RepoThreadSummary>> {
        with_transaction(self, |tx| {
            scope.check_access(tx, caller, false)?;
            let key = scope.key();
            let limit = page_limit(limit)?;
            let thread = thread_on(tx, key, thread_id)?.ok_or_else(unavailable)?;
            let root =
                post_on(tx, key, thread_id, &thread.root_post_id)?.ok_or(BoardError::Internal)?;
            let after = match after.as_deref() {
                Some(anchor) => {
                    let seq: Option<i64> = db(tx
                        .query_row(
                            "SELECT seq FROM board_posts
                             WHERE parent_id = ?1 AND thread_id = ?2 AND post_id = ?3
                               AND post_id <> ?4",
                            params![key, thread_id.0, anchor, thread.root_post_id],
                            |row| row.get(0),
                        )
                        .optional())?;
                    Some(seq.ok_or_else(unavailable)?)
                }
                None => None,
            };
            let mut statement = db(tx.prepare(
                "SELECT p.post_id, p.author_id, p.author_name, p.body,
                        p.mentions_snapshot, p.created_at
                 FROM board_posts p
                 WHERE p.parent_id = ?1 AND p.thread_id = ?2
                   AND p.post_id <> ?3 AND (?4 IS NULL OR p.seq > ?4)
                 ORDER BY p.seq ASC LIMIT ?5",
            ))?;
            let rows = db(statement.query_map(
                params![key, thread_id.0, thread.root_post_id, after, limit + 1],
                PostData::from_row,
            ))?;
            let mut rows = db(rows.collect::<rusqlite::Result<Vec<_>>>())?;
            drop(statement);
            let has_more = rows.len() > limit as usize;
            if has_more {
                rows.truncate(limit as usize);
            }
            let next = if has_more {
                Some(rows.last().ok_or(BoardError::Internal)?.post_id.clone())
            } else {
                None
            };
            let replies = rows
                .into_iter()
                .map(PostData::decode)
                .collect::<BoardResult<Vec<_>>>()?;
            Ok(BoardThreadPage {
                thread: thread.summary()?,
                root,
                replies: BoardPage {
                    items: replies,
                    next,
                },
            })
        })
    }

    pub(crate) fn boards_post(
        &self,
        caller: Option<&AgentId>,
        params: BoardPostParams,
    ) -> BoardResult<BoardPostReceipt> {
        let r = self.post(
            caller,
            Scope::Parent(&params.parent_id),
            &params.client_key,
            &params.draft,
        )?;
        Ok(BoardPostReceipt {
            parent_id: params.parent_id,
            thread_id: r.thread_id,
            post_id: r.post_id,
        })
    }

    pub(crate) fn repo_post(
        &self,
        caller: Option<&AgentId>,
        p: RepoPostParams,
    ) -> BoardResult<RepoPostReceipt> {
        self.post(caller, Scope::Repo(&p.repo_id), &p.client_key, &p.draft)
    }

    fn post(
        &self,
        caller: Option<&AgentId>,
        scope: Scope<'_>,
        client_key: &str,
        draft: &BoardDraft,
    ) -> BoardResult<RepoPostReceipt> {
        with_transaction(self, |tx| {
            let author = scope
                .check_access(tx, caller, true)?
                .ok_or(BoardError::Internal)?;
            let key = scope.key();
            validate_client_key(client_key)?;
            let draft = normalize_draft(draft)?;
            if let Some(receipt) = duplicate_receipt(tx, key, &author, client_key, &draft)? {
                return Ok(receipt);
            }

            if let NormalizedDraft::Reply { thread_id, .. } = &draft {
                thread_on(tx, key, thread_id)?.ok_or_else(unavailable)?;
            }
            let mention_ids = match &draft {
                NormalizedDraft::Root { mention_ids, .. }
                | NormalizedDraft::Reply { mention_ids, .. } => mention_ids,
            };
            let mentions = mention_ids
                .iter()
                .map(|id| scope.member(tx, id))
                .collect::<BoardResult<Vec<_>>>()?;
            let mentions_json =
                serde_json::to_string(&mentions).map_err(|_| BoardError::Internal)?;
            let at = crate::util::now();
            let at_db = timestamp_to_db(at)?;
            let post_id = PostId(crate::util::ulid());

            match draft {
                NormalizedDraft::Root {
                    topic, title, body, ..
                } => {
                    let thread_id = ThreadId(crate::util::ulid());
                    db(tx.execute(
                        "INSERT INTO board_threads(parent_id, thread_id, topic, title,
                             root_post_id, created_at, updated_at, reply_count)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6, 0)",
                        params![
                            key,
                            thread_id.0,
                            topic_to_db(topic),
                            title,
                            post_id.0,
                            at_db
                        ],
                    ))?;
                    insert_post(
                        tx,
                        NewPost {
                            key,
                            thread_id: &thread_id,
                            post_id: &post_id,
                            client_key,
                            author: &author,
                            body: &body,
                            mentions_json: &mentions_json,
                            created_at: at_db,
                        },
                    )?;
                    Ok(RepoPostReceipt { thread_id, post_id })
                }
                NormalizedDraft::Reply {
                    thread_id, body, ..
                } => {
                    insert_post(
                        tx,
                        NewPost {
                            key,
                            thread_id: &thread_id,
                            post_id: &post_id,
                            client_key,
                            author: &author,
                            body: &body,
                            mentions_json: &mentions_json,
                            created_at: at_db,
                        },
                    )?;
                    let changed = db(tx.execute(
                        "UPDATE board_threads
                         SET updated_at = ?1, reply_count = reply_count + 1
                         WHERE parent_id = ?2 AND thread_id = ?3",
                        params![at_db, key, thread_id.0],
                    ))?;
                    if changed != 1 {
                        return Err(BoardError::Internal);
                    }
                    Ok(RepoPostReceipt { thread_id, post_id })
                }
            }
        })
    }
}

fn parent_summary(parent_id: &AgentId, summary: RepoThreadSummary) -> BoardThreadSummary {
    let RepoThreadSummary {
        thread_id,
        topic,
        title,
        created_at,
        updated_at,
        reply_count,
    } = summary;
    BoardThreadSummary {
        parent_id: parent_id.clone(),
        thread_id,
        topic,
        title,
        created_at,
        updated_at,
        reply_count,
    }
}

fn with_transaction<T>(
    registry: &Registry,
    operation: impl FnOnce(&Transaction<'_>) -> BoardResult<T>,
) -> BoardResult<T> {
    let mut connection = registry.conn.lock().map_err(|_| BoardError::Internal)?;
    let tx = connection.transaction().map_err(|_| BoardError::Internal)?;
    let value = operation(&tx)?;
    tx.commit().map_err(|_| BoardError::Internal)?;
    Ok(value)
}

fn db<T>(result: rusqlite::Result<T>) -> BoardResult<T> {
    result.map_err(|_| BoardError::Internal)
}

fn unavailable() -> BoardError {
    BoardError::Refused(UNAVAILABLE.into())
}

fn thread_on(
    tx: &Transaction<'_>,
    key: &str,
    thread_id: &ThreadId,
) -> BoardResult<Option<ThreadData>> {
    let data = db(tx
        .query_row(
            "SELECT thread_id, topic, title, root_post_id, created_at,
                    updated_at, reply_count
             FROM board_threads WHERE parent_id = ?1 AND thread_id = ?2",
            params![key, thread_id.0],
            ThreadData::from_row,
        )
        .optional())?;
    data.map(|data| {
        data.validate()?;
        Ok(data)
    })
    .transpose()
}

fn post_on(
    tx: &Transaction<'_>,
    key: &str,
    thread_id: &ThreadId,
    post_id: &str,
) -> BoardResult<Option<BoardPost>> {
    let data = db(tx
        .query_row(
            "SELECT post_id, author_id, author_name, body, mentions_snapshot, created_at
             FROM board_posts
             WHERE parent_id = ?1 AND thread_id = ?2 AND post_id = ?3",
            params![key, thread_id.0, post_id],
            PostData::from_row,
        )
        .optional())?;
    data.map(PostData::decode).transpose()
}

fn duplicate_receipt(
    tx: &Transaction<'_>,
    key: &str,
    author: &BoardAgent,
    client_key: &str,
    draft: &NormalizedDraft,
) -> BoardResult<Option<RepoPostReceipt>> {
    let existing: Option<DuplicatePost> = db(tx
        .query_row(
            "SELECT p.thread_id, p.post_id, p.body, p.mentions_snapshot,
                    t.root_post_id, t.topic, t.title
             FROM board_posts p
             JOIN board_threads t
               ON t.parent_id = p.parent_id AND t.thread_id = p.thread_id
             WHERE p.parent_id = ?1 AND p.author_id = ?2 AND p.client_key = ?3",
            params![key, author.id.0, client_key],
            |row| {
                Ok(DuplicatePost {
                    thread_id: row.get(0)?,
                    post_id: row.get(1)?,
                    body: row.get(2)?,
                    mentions: row.get(3)?,
                    root_post_id: row.get(4)?,
                    topic: row.get(5)?,
                    title: row.get(6)?,
                })
            },
        )
        .optional())?;
    let Some(existing) = existing else {
        return Ok(None);
    };
    let snapshots: Vec<BoardAgent> =
        serde_json::from_str(&existing.mentions).map_err(|_| BoardError::Internal)?;
    let snapshot_ids: Vec<AgentId> = snapshots.into_iter().map(|agent| agent.id).collect();
    let matches = match draft {
        NormalizedDraft::Root {
            topic,
            title,
            body,
            mention_ids,
        } => {
            existing.post_id == existing.root_post_id
                && topic_from_db(&existing.topic)? == *topic
                && existing.title == *title
                && existing.body == *body
                && snapshot_ids == *mention_ids
        }
        NormalizedDraft::Reply {
            thread_id,
            body,
            mention_ids,
        } => {
            existing.post_id != existing.root_post_id
                && existing.thread_id == thread_id.0
                && existing.body == *body
                && snapshot_ids == *mention_ids
        }
    };
    if !matches {
        return Err(BoardError::Refused("client key already used".into()));
    }
    Ok(Some(RepoPostReceipt {
        thread_id: ThreadId(existing.thread_id),
        post_id: PostId(existing.post_id),
    }))
}

/// One `board_posts` row, as written by [`insert_post`].
struct NewPost<'a> {
    key: &'a str,
    thread_id: &'a ThreadId,
    post_id: &'a PostId,
    client_key: &'a str,
    author: &'a BoardAgent,
    body: &'a str,
    mentions_json: &'a str,
    created_at: i64,
}

fn insert_post(tx: &Transaction<'_>, post: NewPost<'_>) -> BoardResult<()> {
    let NewPost {
        key,
        thread_id,
        post_id,
        client_key,
        author,
        body,
        mentions_json,
        created_at,
    } = post;
    db(tx.execute(
        "INSERT INTO board_posts(parent_id, thread_id, post_id, client_key, author_id,
             author_name, body, mentions_snapshot, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![
            key,
            thread_id.0,
            post_id.0,
            client_key,
            author.id.0,
            author.name,
            body,
            mentions_json,
            created_at
        ],
    ))?;
    Ok(())
}

fn normalize_draft(draft: &BoardDraft) -> BoardResult<NormalizedDraft> {
    match draft {
        BoardDraft::Root {
            topic,
            title,
            body,
            mention_ids,
        } => Ok(NormalizedDraft::Root {
            topic: *topic,
            title: normalize_title(title)?,
            body: normalize_body(body)?,
            mention_ids: normalize_mentions(mention_ids)?,
        }),
        BoardDraft::Reply {
            thread_id,
            body,
            mention_ids,
        } => Ok(NormalizedDraft::Reply {
            thread_id: thread_id.clone(),
            body: normalize_body(body)?,
            mention_ids: normalize_mentions(mention_ids)?,
        }),
    }
}

fn normalize_title(title: &str) -> BoardResult<String> {
    let title = title.trim();
    if title.is_empty() || title.len() > 160 || title.chars().any(forbidden_title_char) {
        return Err(BoardError::InvalidParams(
            "title must be 1–160 UTF-8 bytes on one line".into(),
        ));
    }
    Ok(title.to_owned())
}

fn normalize_body(body: &str) -> BoardResult<String> {
    let body = body.replace("\r\n", "\n");
    if body.trim().is_empty() || body.len() > 4096 {
        return Err(BoardError::InvalidParams(
            "body must be nonblank and at most 4096 UTF-8 bytes".into(),
        ));
    }
    if body
        .chars()
        .any(|ch| (ch.is_control() && ch != '\n' && ch != '\t') || forbidden_bidi(ch))
    {
        return Err(BoardError::InvalidParams(
            "body contains a disallowed control or bidirectional character".into(),
        ));
    }
    Ok(body)
}

fn forbidden_title_char(ch: char) -> bool {
    ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}') || forbidden_bidi(ch)
}

fn forbidden_bidi(ch: char) -> bool {
    matches!(ch as u32, 0x202a..=0x202e | 0x2066..=0x2069)
}

fn normalize_mentions(ids: &[AgentId]) -> BoardResult<Vec<AgentId>> {
    if ids.len() > 8 {
        return Err(BoardError::InvalidParams(
            "mentionIds must contain at most 8 distinct IDs".into(),
        ));
    }
    let mut seen = HashSet::with_capacity(ids.len());
    if ids.iter().any(|id| !seen.insert(id)) {
        return Err(BoardError::InvalidParams(
            "mentionIds must contain at most 8 distinct IDs".into(),
        ));
    }
    Ok(ids.to_vec())
}

fn validate_client_key(key: &str) -> BoardResult<()> {
    if key.is_empty()
        || key.len() > 80
        || !key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(BoardError::InvalidParams(
            "clientKey must be 1–80 ASCII letters, digits, '_' or '-'".into(),
        ));
    }
    Ok(())
}

fn page_limit(limit: Option<u32>) -> BoardResult<u32> {
    let limit = limit.unwrap_or(DEFAULT_PAGE_SIZE);
    if !(1..=MAX_PAGE_SIZE).contains(&limit) {
        return Err(BoardError::InvalidParams(
            "limit must be between 1 and 50".into(),
        ));
    }
    Ok(limit)
}

fn topic_to_db(topic: BoardTopic) -> &'static str {
    match topic {
        BoardTopic::Contract => "contract",
        BoardTopic::Question => "question",
        BoardTopic::Handoff => "handoff",
    }
}

fn topic_from_db(topic: &str) -> BoardResult<BoardTopic> {
    match topic {
        "contract" => Ok(BoardTopic::Contract),
        "question" => Ok(BoardTopic::Question),
        "handoff" => Ok(BoardTopic::Handoff),
        _ => Err(BoardError::Internal),
    }
}

fn timestamp_from_db(value: i64) -> BoardResult<Timestamp> {
    u64::try_from(value)
        .map(Timestamp)
        .map_err(|_| BoardError::Internal)
}

fn timestamp_to_db(value: Timestamp) -> BoardResult<i64> {
    i64::try_from(value.0).map_err(|_| BoardError::Internal)
}

#[cfg(test)]
mod tests {
    use demi_protocol::agent::Role;
    use demi_protocol::board::{
        BoardDraft, BoardPostParams, BoardThreadParams, BoardThreadsParams, BoardTopic,
    };
    use demi_protocol::ids::AgentId;
    use rusqlite::{Connection, params};

    use super::super::{DDL as REGISTRY_DDL, Registry, SCHEMA_VERSION};
    use super::{BoardError, UNAVAILABLE};
    use crate::daemon::test_support::{record, temp_registry};

    fn has_object(conn: &Connection, kind: &str, name: &str) -> rusqlite::Result<bool> {
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = ?1 AND name = ?2)",
            params![kind, name],
            |row| row.get(0),
        )
    }

    fn agent(
        id: &str,
        name: &str,
        parent: Option<&str>,
        role: Role,
    ) -> crate::registry::AgentRecord {
        let mut agent = record(AgentId::from(id));
        agent.name = name.into();
        agent.parent_id = parent.map(AgentId::from);
        agent.cwd = "/same/repo".into();
        agent.spec.cwd = agent.cwd.clone();
        if role == Role::Director {
            agent.role = Role::Director;
            agent.spec.role = Role::Director;
            agent.depth = 0;
        }
        agent
    }

    fn root(
        parent_id: AgentId,
        key: &str,
        title: &str,
        body: &str,
        mention_ids: Vec<AgentId>,
    ) -> BoardPostParams {
        BoardPostParams {
            parent_id,
            client_key: key.into(),
            draft: BoardDraft::Root {
                topic: BoardTopic::Contract,
                title: title.into(),
                body: body.into(),
                mention_ids,
            },
        }
    }

    fn threads(parent_id: AgentId, limit: Option<u32>) -> BoardThreadsParams {
        BoardThreadsParams {
            parent_id,
            after: None,
            limit,
        }
    }

    #[test]
    fn board_title_must_be_one_line() {
        for separator in ['\n', '\r', '\u{0085}', '\u{2028}', '\u{2029}'] {
            assert!(super::normalize_title(&format!("one{separator}two")).is_err());
        }
        assert_eq!(super::normalize_title("  one  ").unwrap(), "one");
    }

    #[test]
    fn board_schema_is_additive_idempotent_and_keeps_schema_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("demi.db");

        // Simulate an existing schema-1 registry before board tables existed.
        let legacy = Connection::open(&path).unwrap();
        legacy.execute_batch(REGISTRY_DDL).unwrap();
        legacy
            .execute(
                "INSERT INTO meta(key, value) VALUES ('schema_version', '1')",
                [],
            )
            .unwrap();
        legacy
            .execute(
                "INSERT INTO meta(key, value) VALUES ('board_test_marker', 'preserved')",
                [],
            )
            .unwrap();
        assert!(!has_object(&legacy, "table", "board_threads").unwrap());
        assert!(!has_object(&legacy, "table", "board_posts").unwrap());
        drop(legacy);

        drop(Registry::open(&path).unwrap());
        let conn = Connection::open(&path).unwrap();
        let version: String = conn
            .query_row(
                "SELECT value FROM meta WHERE key = 'schema_version'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let marker: String = conn
            .query_row(
                "SELECT value FROM meta WHERE key = 'board_test_marker'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(version, SCHEMA_VERSION);
        assert_eq!(marker, "preserved");
        assert!(has_object(&conn, "table", "board_threads").unwrap());
        assert!(has_object(&conn, "table", "board_posts").unwrap());
        for table in ["repo_boards", "repo_board_members", "repo_board_dispatch"] {
            assert!(has_object(&conn, "table", table).unwrap());
        }
        assert!(has_object(&conn, "index", "board_threads_parent_creation").unwrap());
        assert!(has_object(&conn, "index", "board_posts_thread_order").unwrap());
        assert!(path.exists(), "schema-1 registry was not renamed aside");
        assert_eq!(
            std::fs::read_dir(dir.path())
                .unwrap()
                .filter_map(std::result::Result::ok)
                .filter(|entry| entry.file_name().to_string_lossy().ends_with(".old"))
                .count(),
            0,
            "additive board DDL must not trigger a schema reset"
        );
        drop(conn);

        // Connecting again must leave the additive schema stable.
        drop(Registry::open(&path).unwrap());
        let conn = Connection::open(&path).unwrap();
        let count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name LIKE 'board_%'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count, 2);
    }

    #[test]
    fn repo_grants_require_matching_launch_and_only_join_directors_on_that_board() {
        use crate::workspace::BoardStore;
        use demi_protocol::board::{RepoPostParams, RepoThreadsParams};
        let (_dir, reg) = temp_registry();
        let store = BoardStore {
            root: "/repo".into(),
            device: 1,
            inode: 10,
        };
        let clone = BoardStore {
            root: "/repo".into(),
            device: 1,
            inode: 20,
        };
        let a = agent("a", "Alpha", None, Role::Director);
        let b = agent("b", "Bravo", None, Role::Director);
        let c = agent("c", "Charlie", None, Role::Director);
        reg.insert_scheduled_agent_with_workspace(&b, None, None, None, true, (None, &[]))
            .unwrap();
        for director in [&a, &b, &c] {
            if director.id != b.id {
                reg.insert_agent(director).unwrap();
            }
            let child_id = format!("{}-child", director.id);
            let child = agent(&child_id, &child_id, Some(&director.id.0), Role::Worker);
            reg.insert_scheduled_agent_with_workspace(
                &child,
                None,
                None,
                None,
                false,
                (Some(&store), &[]),
            )
            .unwrap();
            assert!(
                reg.board_repos(Some(&director.id)).unwrap().is_empty(),
                "a queued dispatch confers no membership"
            );
            reg.commit_repo_board_grant(
                &child.id,
                Some(if director.id == c.id { &clone } else { &store }),
            )
            .unwrap();
        }
        let a_boards = reg.board_repos(Some(&a.id)).unwrap();
        assert_eq!(a_boards.len(), 1);
        assert_eq!(a_boards, reg.board_repos(Some(&b.id)).unwrap());
        assert_eq!(a_boards, reg.board_repos(None).unwrap());
        assert!(
            reg.board_repos(Some(&c.id)).unwrap().is_empty(),
            "same path but different store at launch"
        );
        let board = a_boards[0].repo_id.clone();
        let draft = root(
            a.id.clone(),
            "note",
            "Contract",
            "read deliberately",
            vec![b.id.clone()],
        )
        .draft;
        let post = RepoPostParams {
            repo_id: board.clone(),
            client_key: "note".into(),
            draft,
        };
        let thread = reg.repo_post(Some(&a.id), post.clone()).unwrap();
        let reply = RepoPostParams {
            repo_id: board.clone(),
            client_key: "reply".into(),
            draft: BoardDraft::Reply {
                thread_id: thread.thread_id,
                body: "Read.".into(),
                mention_ids: vec![a.id.clone()],
            },
        };
        reg.repo_post(Some(&b.id), reply).unwrap();
        let query = RepoThreadsParams {
            repo_id: board,
            after: None,
            limit: None,
        };
        assert_eq!(
            reg.repo_threads(Some(&b.id), query.clone()).unwrap().items[0].reply_count,
            1
        );
        assert!(reg.repo_threads(Some(&c.id), query.clone()).is_err());
        assert!(
            reg.boards_threads(Some(&b.id), threads(a.id.clone(), None))
                .is_err(),
            "repo membership is not a parent edge"
        );
        reg.remove_agent(&a.id).unwrap();
        assert!(reg.repo_threads(Some(&a.id), query.clone()).is_err());
        assert_eq!(reg.repo_threads(None, query).unwrap().items.len(), 1);
    }

    #[test]
    fn parent_and_immediate_children_are_scoped_and_owner_is_read_only() {
        let (_dir, reg) = temp_registry();
        let parent = agent("parent", "API", None, Role::Worker);
        let child = agent("child", "UI", Some("parent"), Role::Worker);
        let grandchild = agent("grandchild", "nested", Some("child"), Role::Worker);
        let outsider = agent("director", "Demi", None, Role::Director);
        let other_parent = agent("other", "Other", None, Role::Worker);
        for row in [&parent, &child, &grandchild, &outsider, &other_parent] {
            reg.insert_agent(row).unwrap();
        }

        let posted = reg
            .boards_post(
                Some(&parent.id),
                root(
                    parent.id.clone(),
                    "root-a",
                    "Status schema",
                    "Use `state`.",
                    vec![child.id.clone()],
                ),
            )
            .unwrap();
        let listed = reg
            .boards_threads(Some(&child.id), threads(parent.id.clone(), None))
            .unwrap();
        assert_eq!(listed.items.len(), 1);
        assert_eq!(listed.items[0].thread_id, posted.thread_id);

        let detail = reg
            .boards_thread(
                Some(&parent.id),
                BoardThreadParams {
                    parent_id: parent.id.clone(),
                    thread_id: posted.thread_id.clone(),
                    after: None,
                    limit: None,
                },
            )
            .unwrap();
        assert_eq!(detail.root.mentions[0].id, child.id);
        assert_eq!(detail.root.mentions[0].name, child.name);

        // Role, common cwd/repository, and transitive ancestry do not grant access.
        for unauthorized in [&grandchild.id, &outsider.id] {
            assert_eq!(
                reg.boards_threads(Some(unauthorized), threads(parent.id.clone(), None)),
                Err(BoardError::Refused(UNAVAILABLE.into()))
            );
        }

        // Owner-class reads any live parent's board, including an empty one.
        let owner_empty = reg
            .boards_threads(None, threads(other_parent.id.clone(), None))
            .unwrap();
        assert!(owner_empty.items.is_empty());
        assert_eq!(
            reg.boards_post(
                None,
                root(parent.id.clone(), "owner-key", "title", "body", vec![])
            ),
            Err(BoardError::Refused("owner access is read-only".into()))
        );

        // An existing thread on another board is indistinguishable from a miss.
        let other_post = reg
            .boards_post(
                Some(&other_parent.id),
                root(other_parent.id.clone(), "root-b", "Other", "body", vec![]),
            )
            .unwrap();
        let cross_board = reg
            .boards_thread(
                Some(&child.id),
                BoardThreadParams {
                    parent_id: parent.id.clone(),
                    thread_id: other_post.thread_id,
                    after: None,
                    limit: None,
                },
            )
            .unwrap_err();
        let missing = reg
            .boards_thread(
                Some(&child.id),
                BoardThreadParams {
                    parent_id: parent.id,
                    thread_id: "not-a-thread".into(),
                    after: None,
                    limit: None,
                },
            )
            .unwrap_err();
        assert_eq!(cross_board, missing);
        assert_eq!(cross_board, BoardError::Refused(UNAVAILABLE.into()));
    }

    #[test]
    fn direct_child_removal_preserves_snapshots_and_parent_removal_rolls_back() {
        let (_dir, reg) = temp_registry();
        let parent = agent("parent", "API", None, Role::Worker);
        let child = agent("child", "UI", Some("parent"), Role::Worker);
        reg.insert_agent(&parent).unwrap();
        reg.insert_agent(&child).unwrap();
        let receipt = reg
            .boards_post(
                Some(&parent.id),
                root(
                    parent.id.clone(),
                    "root-key",
                    "Contract",
                    "root",
                    vec![child.id.clone()],
                ),
            )
            .unwrap();
        reg.boards_post(
            Some(&child.id),
            BoardPostParams {
                parent_id: parent.id.clone(),
                client_key: "reply-key".into(),
                draft: BoardDraft::Reply {
                    thread_id: receipt.thread_id.clone(),
                    body: "reply".into(),
                    mention_ids: vec![],
                },
            },
        )
        .unwrap();

        reg.remove_agent(&child.id).unwrap();
        assert_eq!(
            reg.boards_threads(Some(&child.id), threads(parent.id.clone(), None)),
            Err(BoardError::Refused(UNAVAILABLE.into()))
        );
        let detail = reg
            .boards_thread(
                Some(&parent.id),
                BoardThreadParams {
                    parent_id: parent.id.clone(),
                    thread_id: receipt.thread_id.clone(),
                    after: None,
                    limit: None,
                },
            )
            .unwrap();
        assert_eq!(detail.thread.reply_count, 1);
        assert_eq!(detail.replies.items[0].author.id, child.id);
        assert_eq!(detail.replies.items[0].author.name, child.name);
        assert_eq!(detail.replies.items[0].body, "reply");

        reg.with(|conn| {
            conn.execute_batch(
                "CREATE TRIGGER fail_parent_removal BEFORE DELETE ON agents
                 WHEN OLD.id = 'parent' BEGIN
                   SELECT RAISE(ABORT, 'blocked for board-store test');
                 END;",
            )
        })
        .unwrap();
        assert!(reg.remove_agent(&parent.id).is_err());
        let after_rollback: (i64, i64, i64) = reg
            .with(|conn| {
                Ok((
                    conn.query_row(
                        "SELECT COUNT(*) FROM agents WHERE id = ?1",
                        [&parent.id.0],
                        |row| row.get(0),
                    )?,
                    conn.query_row("SELECT COUNT(*) FROM board_threads", [], |row| row.get(0))?,
                    conn.query_row("SELECT COUNT(*) FROM board_posts", [], |row| row.get(0))?,
                ))
            })
            .unwrap();
        assert_eq!(after_rollback, (1, 1, 2));
        reg.with(|conn| conn.execute_batch("DROP TRIGGER fail_parent_removal"))
            .unwrap();

        reg.remove_agent(&parent.id).unwrap();
        let remaining: (i64, i64) = reg
            .with(|conn| {
                Ok((
                    conn.query_row("SELECT COUNT(*) FROM board_threads", [], |row| row.get(0))?,
                    conn.query_row("SELECT COUNT(*) FROM board_posts", [], |row| row.get(0))?,
                ))
            })
            .unwrap();
        assert_eq!(remaining, (0, 0));
    }

    #[test]
    fn retry_is_idempotent_after_mentioned_child_removal() {
        let (_dir, reg) = temp_registry();
        let parent = agent("parent", "API", None, Role::Worker);
        let child = agent("child", "UI", Some("parent"), Role::Worker);
        reg.insert_agent(&parent).unwrap();
        reg.insert_agent(&child).unwrap();
        let params = root(
            parent.id.clone(),
            "retry-key",
            "Title",
            "Body\r\ncontinued",
            vec![child.id.clone()],
        );
        let first = reg.boards_post(Some(&parent.id), params.clone()).unwrap();
        reg.remove_agent(&child.id).unwrap();
        let retry = reg.boards_post(Some(&parent.id), params).unwrap();
        assert_eq!(retry, first);

        let mut changed = root(parent.id.clone(), "retry-key", "Title", "different", vec![]);
        assert_eq!(
            reg.boards_post(Some(&parent.id), changed.clone()),
            Err(BoardError::Refused("client key already used".into()))
        );
        changed.client_key = "bad key".into();
        assert!(matches!(
            reg.boards_post(Some(&parent.id), changed),
            Err(BoardError::InvalidParams(_))
        ));
        let detail = reg
            .boards_thread(
                Some(&parent.id),
                BoardThreadParams {
                    parent_id: parent.id.clone(),
                    thread_id: first.thread_id,
                    after: None,
                    limit: None,
                },
            )
            .unwrap();
        assert_eq!(detail.root.body, "Body\ncontinued");
        assert_eq!(
            detail.root.mentions[0],
            super::BoardAgent {
                id: child.id,
                name: child.name,
            }
        );
    }

    #[test]
    fn pages_are_bound_to_parent_and_preserve_creation_and_reply_order() {
        let (_dir, reg) = temp_registry();
        let parent = agent("parent", "API", None, Role::Worker);
        let child = agent("child", "UI", Some("parent"), Role::Worker);
        let other = agent("other", "Other", None, Role::Worker);
        for row in [&parent, &child, &other] {
            reg.insert_agent(row).unwrap();
        }
        let mut roots = Vec::new();
        for index in 0..3 {
            roots.push(
                reg.boards_post(
                    Some(&parent.id),
                    root(
                        parent.id.clone(),
                        &format!("root-{index}"),
                        &format!("Thread {index}"),
                        &format!("Root {index}"),
                        vec![],
                    ),
                )
                .unwrap(),
            );
        }
        for index in 0..2 {
            reg.boards_post(
                Some(&child.id),
                BoardPostParams {
                    parent_id: parent.id.clone(),
                    client_key: format!("reply-{index}"),
                    draft: BoardDraft::Reply {
                        thread_id: roots[0].thread_id.clone(),
                        body: format!("Reply {index}"),
                        mention_ids: vec![],
                    },
                },
            )
            .unwrap();
        }

        let first = reg
            .boards_threads(Some(&parent.id), threads(parent.id.clone(), Some(2)))
            .unwrap();
        assert_eq!(first.items.len(), 2);
        assert!(first.next.is_some());
        assert_eq!(first.items[0].thread_id, roots[2].thread_id);
        assert_eq!(first.items[1].thread_id, roots[1].thread_id);
        let second = reg
            .boards_threads(
                Some(&parent.id),
                BoardThreadsParams {
                    parent_id: parent.id.clone(),
                    after: first.next,
                    limit: Some(2),
                },
            )
            .unwrap();
        assert_eq!(second.items.len(), 1);
        assert_eq!(second.items[0].thread_id, roots[0].thread_id);
        assert!(second.next.is_none());

        let cross_cursor = reg
            .boards_threads(
                Some(&other.id),
                BoardThreadsParams {
                    parent_id: other.id.clone(),
                    after: reg
                        .boards_threads(Some(&parent.id), threads(parent.id.clone(), Some(1)))
                        .unwrap()
                        .next,
                    limit: Some(1),
                },
            )
            .unwrap_err();
        assert_eq!(cross_cursor, BoardError::Refused(UNAVAILABLE.into()));

        let detail = reg
            .boards_thread(
                Some(&parent.id),
                BoardThreadParams {
                    parent_id: parent.id.clone(),
                    thread_id: roots[0].thread_id.clone(),
                    after: None,
                    limit: Some(1),
                },
            )
            .unwrap();
        assert_eq!(detail.replies.items[0].body, "Reply 0");
        let root_as_anchor = reg
            .boards_thread(
                Some(&parent.id),
                BoardThreadParams {
                    parent_id: parent.id.clone(),
                    thread_id: roots[0].thread_id.clone(),
                    after: Some(detail.root.post_id.0.clone()),
                    limit: Some(1),
                },
            )
            .unwrap_err();
        assert_eq!(root_as_anchor, BoardError::Refused(UNAVAILABLE.into()));
        let later = reg
            .boards_thread(
                Some(&parent.id),
                BoardThreadParams {
                    parent_id: parent.id.clone(),
                    thread_id: roots[0].thread_id.clone(),
                    after: detail.replies.next.clone(),
                    limit: Some(1),
                },
            )
            .unwrap();
        assert_eq!(later.replies.items[0].body, "Reply 1");
        assert!(later.replies.next.is_none());
        let cross_thread_anchor = reg
            .boards_thread(
                Some(&parent.id),
                BoardThreadParams {
                    parent_id: parent.id.clone(),
                    thread_id: roots[1].thread_id.clone(),
                    after: detail.replies.next,
                    limit: Some(1),
                },
            )
            .unwrap_err();
        assert_eq!(cross_thread_anchor, BoardError::Refused(UNAVAILABLE.into()));
        assert!(matches!(
            reg.boards_threads(Some(&parent.id), threads(parent.id.clone(), Some(0))),
            Err(BoardError::InvalidParams(_))
        ));
    }
}
