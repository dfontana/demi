//! Parent-scoped project-message-board wire vocabulary (`boards.*`).
//!
//! These types define the additive board protocol only. Authorization,
//! validation that depends on agent topology, and persistence belong to the
//! daemon; callers cannot supply an author override.

use crate::ids::{AgentId, Timestamp};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

macro_rules! board_id {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[derive(
            Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
        )]
        #[serde(transparent)]
        pub struct $name(pub String);

        impl From<&str> for $name {
            fn from(value: &str) -> Self {
                Self(value.to_owned())
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(&self.0)
            }
        }
    };
}

board_id!(
    /// A board-local thread ID (an opaque ULID).
    ThreadId
);
board_id!(
    /// A board-local post ID (an opaque ULID).
    PostId
);

board_id!(
    /// A daemon-issued opaque repository board key. Not a path or an agent ID.
    RepoBoardId
);

/// Repository boards visible to the requesting director (owner: all).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RepoBoard {
    pub repo_id: RepoBoardId,
    pub repo_root: String,
}

/// A current agent identity or an immutable display-name snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BoardAgent {
    pub id: AgentId,
    pub name: String,
}

/// A thread's root topic.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BoardTopic {
    Contract,
    Question,
    Handoff,
}

/// A new root post or a flat reply. The author is derived from the RPC
/// connection and cannot be supplied in a draft.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum BoardDraft {
    Root {
        topic: BoardTopic,
        title: String,
        body: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        mention_ids: Vec<AgentId>,
    },
    Reply {
        thread_id: ThreadId,
        body: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        mention_ids: Vec<AgentId>,
    },
}

/// Summary of a thread, ordered by immutable creation order in list results.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BoardThreadSummary {
    pub parent_id: AgentId,
    pub thread_id: ThreadId,
    pub topic: BoardTopic,
    pub title: String,
    pub created_at: Timestamp,
    /// Last post time.
    pub updated_at: Timestamp,
    pub reply_count: u32,
}

/// A repository thread, local to the requested repoId.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RepoThreadSummary {
    pub thread_id: ThreadId,
    pub topic: BoardTopic,
    pub title: String,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    pub reply_count: u32,
}

/// An immutable post with author and mention snapshots.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BoardPost {
    pub post_id: PostId,
    pub author: BoardAgent,
    pub body: String,
    pub mentions: Vec<BoardAgent>,
    pub created_at: Timestamp,
}

/// A keyset-paged result. `next` is present as a key whose value is null when
/// there is no following page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BoardPage<T> {
    pub items: Vec<T>,
    pub next: Option<String>,
}

/// The thread detail pins its root separately; replies never repeat it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BoardThreadPage<T = BoardThreadSummary> {
    pub thread: T,
    pub root: BoardPost,
    pub replies: BoardPage<BoardPost>,
}

/// Receipt returned after a post has committed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BoardPostReceipt {
    pub parent_id: AgentId,
    pub thread_id: ThreadId,
    pub post_id: PostId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RepoPostReceipt {
    pub thread_id: ThreadId,
    pub post_id: PostId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RepoThreadsParams {
    pub repo_id: RepoBoardId,
    pub after: Option<String>,
    pub limit: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RepoThreadParams {
    pub repo_id: RepoBoardId,
    pub thread_id: ThreadId,
    pub after: Option<String>,
    pub limit: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RepoPostParams {
    pub repo_id: RepoBoardId,
    pub client_key: String,
    pub draft: BoardDraft,
}

/// `boards.threads`: a creation-ordered thread list for one parent node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BoardThreadsParams {
    pub parent_id: AgentId,
    /// Opaque continuation cursor bound to this method and parent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<String>,
    /// Defaults to 20; valid values are 1 through 50.
    #[schemars(range(min = 1, max = 50))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

/// `boards.thread`: one thread and its separately paged replies.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BoardThreadParams {
    pub parent_id: AgentId,
    pub thread_id: ThreadId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<String>,
    #[schemars(range(min = 1, max = 50))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

/// `boards.post`: no actor/author override; it is bound to the connection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BoardPostParams {
    pub parent_id: AgentId,
    pub client_key: String,
    pub draft: BoardDraft,
}
