//! What the renderer draws: a trimmed view of the transcript. `acp.rs`
//! builds these from normalized ACP entries.
use std::path::PathBuf;

/// An image block from the transcript.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Image {
    pub mime: String,
    /// Base64; empty when the adapter dropped an oversized payload.
    pub data: String,
}

pub type ItemId = u64;
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ToolKind {
    Read,
    Search,
    Execute,
    /// Prose-producing tools (delegation, fetch): output renders as Markdown.
    Prose,
    Other,
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ToolStatus {
    Pending,
    Running,
    Done,
    Failed,
}
#[derive(PartialEq, Eq)]
pub enum ToolOut {
    Text(String),
    Markdown(String),
    Diff {
        path: PathBuf,
        old: Option<String>,
        new: String,
    },
    Terminal(String),
    Image(Image),
}
#[derive(PartialEq, Eq)]
pub struct Tool {
    pub name: String, // harness tool name, MCP unwrapped ("linear.get_issue")
    pub kind: ToolKind,
    pub params: String, // adapter-provided one-line params ("src/range.ts", "$ npm test")
    pub status: ToolStatus,
    pub output: Vec<ToolOut>,
    pub summary: Option<String>, // adapter override; else derived from output
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Level {
    Info,
    Warn,
    Error,
}
#[derive(PartialEq, Eq)]
pub enum ItemBody {
    User(String),
    /// Plain director-origin input, such as a dispatch task.
    DirectorInput(String),
    /// A user turn made only of result/request envelopes: collapsed to one
    /// row each; expands like a tool. A display label isn't receipt evidence.
    Mail(String),
    /// One intact message-shaped input with agent or director origin. The
    /// envelope's display name does not attest the individual sender.
    AgentMail {
        name: String,
        markdown: String,
    },
    /// Markdown.
    Assistant(String),
    /// A selected reply in an alternate, presentation-only transcript view.
    Reply(Reply),
    /// An image in a user or agent message.
    Image(Image),
    /// Collapsed to one tool-style row; expands like a tool.
    Thinking {
        text: String,
    },
    Tool(Tool),
    /// Harness or Demi notices, compaction markers.
    Notice {
        level: Level,
        text: String,
    },
}
#[derive(PartialEq, Eq)]
pub struct Reply {
    pub label: String,
    pub read: bool,
    pub body: ReplyBody,
}

#[derive(PartialEq, Eq)]
pub enum ReplyBody {
    Markdown(String),
    Indexed { label: String, text: String },
}

#[derive(PartialEq, Eq)]
pub struct Item {
    pub id: ItemId,
    pub rev: u64,
    pub body: ItemBody,
}
