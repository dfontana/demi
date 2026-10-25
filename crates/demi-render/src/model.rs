//! What the renderer draws: a trimmed view of the transcript. `acp.rs`
//! builds these from normalized ACP entries.
use std::path::PathBuf;

pub type ItemId = u64;
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ToolKind {
    Read,
    Search,
    Edit,
    Execute,
    Fetch,
    Delegate,
    Todo,
    Mcp,
    Question,
    Other,
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ToolStatus {
    Pending,
    Running,
    Done,
    Failed,
    Cancelled,
}
pub enum ToolOut {
    Text(String),
    Markdown(String),
    Diff {
        path: PathBuf,
        old: Option<String>,
        new: String,
    },
    Terminal {
        text: String,
        exit_code: Option<i32>,
    },
}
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
pub enum ItemBody {
    User(String),
    /// Markdown.
    Assistant(String),
    /// Collapsed to one tool-style row; expands like a tool.
    Thinking {
        text: String,
        redacted: bool,
    },
    Tool(Tool),
    /// Harness or Demi notices, compaction markers.
    Notice {
        level: Level,
        text: String,
    },
}
pub struct Item {
    pub id: ItemId,
    pub rev: u64,
    pub body: ItemBody,
}
