//! Repository-board discovery, membership and board scope checks. A queued
//! placement is intent, not authority. Only a verified launch consumes it.
//! The owner can also opt into verified grants when creating a director.

use super::{BoardError, BoardResult, READ_ONLY, Registry, db, unavailable, with_transaction};
use crate::registry::{AgentRecord, to_json};
use crate::workspace::BoardStore;
use demi_protocol::agent::Role;
use demi_protocol::board::{BoardAgent, RepoBoard, RepoBoardId};
use demi_protocol::ids::AgentId;
use rusqlite::{OptionalExtension, Transaction, params};

pub(in crate::registry) const REPO_DDL: &str = r#"
CREATE TABLE IF NOT EXISTS repo_boards (
  id TEXT PRIMARY KEY, root TEXT NOT NULL, device INTEGER NOT NULL, inode INTEGER NOT NULL,
  UNIQUE(root,device,inode)
);
CREATE TABLE IF NOT EXISTS repo_board_members (
  agent_id TEXT NOT NULL, board_id TEXT NOT NULL, PRIMARY KEY(agent_id,board_id)
);
CREATE TABLE IF NOT EXISTS repo_board_dispatch (
  child_id TEXT PRIMARY KEY, director_id TEXT NOT NULL, root TEXT NOT NULL, device INTEGER NOT NULL, inode INTEGER NOT NULL
);
"#;

pub(super) enum Scope<'a> {
    Parent(&'a AgentId),
    Repo(&'a RepoBoardId),
}

impl Scope<'_> {
    pub(super) fn key(&self) -> &str {
        match self {
            Self::Parent(id) => &id.0,
            Self::Repo(id) => &id.0,
        }
    }

    pub(super) fn check_access(
        &self,
        tx: &Transaction<'_>,
        caller: Option<&AgentId>,
        write: bool,
    ) -> BoardResult<Option<BoardAgent>> {
        let sql = match self {
            Self::Parent(_) => "SELECT EXISTS(SELECT 1 FROM agents WHERE id=?1)",
            Self::Repo(_) => "SELECT EXISTS(SELECT 1 FROM repo_boards WHERE id=?1)",
        };
        if !db(tx.query_row(sql, [self.key()], |r| r.get::<_, bool>(0)))? {
            return Err(unavailable());
        }
        match caller {
            Some(id) => self.member(tx, id).map(Some),
            None if write => Err(BoardError::Refused(READ_ONLY.into())),
            None => Ok(None),
        }
    }

    pub(super) fn member(&self, tx: &Transaction<'_>, id: &AgentId) -> BoardResult<BoardAgent> {
        let name: Option<String> = db(match self {
            Self::Parent(parent) => tx.query_row("SELECT name FROM agents WHERE id=?1 AND (id=?2 OR parent_id=?2)", params![id.0,parent.0], |r| r.get(0)),
            Self::Repo(repo) => tx.query_row("SELECT a.name FROM repo_board_members m JOIN agents a ON a.id=m.agent_id
              WHERE m.agent_id=?1 AND m.board_id=?2 AND a.role=?3 AND a.parent_id IS NULL AND a.depth=0", params![id.0,repo.0,to_json(&Role::Director)], |r| r.get(0)),
        }.optional())?;
        Ok(BoardAgent {
            id: id.clone(),
            name: name.ok_or_else(unavailable)?,
        })
    }
}

impl Registry {
    /// Fixed at dispatch; reparenting an already-queued child cannot confer a
    /// grant on its successor. No backfill from pre-existing workspace rows.
    pub(in crate::registry) fn plan_repo_board_grant(
        tx: &Transaction<'_>,
        child: &AgentRecord,
        store: Option<&BoardStore>,
    ) -> rusqlite::Result<()> {
        if let (Some(parent), Some(store)) = (&child.parent_id, store) {
            tx.execute("INSERT INTO repo_board_dispatch(child_id,director_id,root,device,inode)
                SELECT ?1,id,?2,?3,?4 FROM agents WHERE id=?5 AND role=?6 AND parent_id IS NULL AND depth=0",
                params![child.id.0,store.root,store.device,store.inode,parent.0,to_json(&Role::Director)])?;
        }
        Ok(())
    }

    pub(crate) fn has_pending_board_grant(&self, child: &AgentId) -> crate::util::Result<bool> {
        self.with(|c| {
            c.query_row(
                "SELECT EXISTS(SELECT 1 FROM repo_board_dispatch WHERE child_id=?1)",
                [&child.0],
                |r| r.get(0),
            )
        })
    }

    /// A launch consumes its dispatch-time candidate only after exec readiness.
    /// Never grant on admission alone, a failed launch, or a different store.
    pub(crate) fn commit_repo_board_grant(
        &self,
        child: &AgentId,
        actual: Option<&BoardStore>,
    ) -> crate::util::Result<()> {
        self.with_tx(|tx| {
            if let Some(store @ BoardStore {root,device,inode}) = actual && let Some(director) = tx.query_row("SELECT d.director_id FROM repo_board_dispatch d JOIN agents a ON a.id=d.director_id
                WHERE d.child_id=?1 AND d.root=?2 AND d.device=?3 AND d.inode=?4 AND a.role=?5 AND a.parent_id IS NULL AND a.depth=0",
                params![child.0,root,device,inode,to_json(&Role::Director)], |r| r.get::<_,String>(0)).optional()? {
                Self::grant_director_store(tx, &director, store)?;
            }
            tx.execute("DELETE FROM repo_board_dispatch WHERE child_id=?1", [&child.0])?;
            Ok(())
        })
    }

    pub(in crate::registry) fn grant_director_store(
        tx: &Transaction<'_>,
        director: &str,
        store: &BoardStore,
    ) -> rusqlite::Result<()> {
        let BoardStore {
            root,
            device,
            inode,
        } = store;
        tx.execute(
            "INSERT INTO repo_boards(id,root,device,inode) VALUES (?1,?2,?3,?4)
            ON CONFLICT(root,device,inode) DO NOTHING",
            params![format!("repo:{}", crate::util::ulid()), root, device, inode],
        )?;
        tx.execute(
            "INSERT INTO repo_board_members(agent_id,board_id) SELECT ?1,id FROM repo_boards
            WHERE root=?2 AND device=?3 AND inode=?4 ON CONFLICT DO NOTHING",
            params![director, root, device, inode],
        )?;
        Ok(())
    }

    pub(crate) fn known_board_stores(&self) -> crate::util::Result<Vec<BoardStore>> {
        self.with(|c| {
            let mut rows = c.prepare("SELECT root,device,inode FROM repo_boards ORDER BY root")?;
            rows.query_map([], |r| {
                Ok(BoardStore {
                    root: r.get(0)?,
                    device: r.get(1)?,
                    inode: r.get(2)?,
                })
            })?
            .collect()
        })
    }

    pub(crate) fn board_repos(&self, caller: Option<&AgentId>) -> BoardResult<Vec<RepoBoard>> {
        with_transaction(self, |tx| {
            let mut s = db(tx.prepare("SELECT b.id,b.root FROM repo_boards b WHERE ?1 IS NULL OR EXISTS (
                SELECT 1 FROM repo_board_members m JOIN agents a ON a.id=m.agent_id
                WHERE m.board_id=b.id AND m.agent_id=?1 AND a.role=?2 AND a.parent_id IS NULL AND a.depth=0)
                ORDER BY b.root,b.id"))?;
            let rows = db(s.query_map(
                params![caller.map(|id| &id.0), to_json(&Role::Director)],
                |r| {
                    Ok(RepoBoard {
                        repo_id: RepoBoardId(r.get(0)?),
                        repo_root: r.get(1)?,
                    })
                },
            ))?;
            db(rows.collect())
        })
    }
}
