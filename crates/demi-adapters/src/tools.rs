//! Tool classification (DESIGN §6): the table is data; unknown tools fall
//! back to `Other` with the tool name as the title.

use std::path::{Path, PathBuf};

use demi_protocol::acp::{ToolCallLocation, ToolKind};
use demi_protocol::meta::ExtraToolKind;
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Class {
    Read,
    Search,
    Edit,
    Write,
    Execute,
    Fetch,
    Delegate,
    /// Demi's `dispatch`: its title is the launched agent's metadata.
    Dispatch,
    Todo,
    Mcp,
    Question,
    Other,
}

/// The one Pi-name table used by both codec classification and bridge allowlists.
/// Each row is `(tool name, class, Demi bridge tool)`.
const PI_TOOLS: &[(&str, Class, bool)] = &[
    ("read", Class::Read, false),
    ("ls", Class::Read, false),
    ("grep", Class::Search, false),
    ("find", Class::Search, false),
    ("edit", Class::Edit, false),
    ("write", Class::Write, false),
    ("bash", Class::Execute, false),
    ("web_fetch", Class::Fetch, false),
    ("web_search", Class::Fetch, false),
    ("subagent", Class::Delegate, false),
    ("dispatch", Class::Dispatch, true),
    ("send", Class::Other, true),
    ("agents", Class::Other, true),
    ("stop", Class::Other, true),
    ("remove", Class::Other, true),
    ("wait", Class::Delegate, true),
    ("result", Class::Delegate, true),
    ("inbox", Class::Other, true),
    ("answer", Class::Other, true),
    ("todo", Class::Todo, false),
    ("mcp", Class::Mcp, false),
    ("ask_user_question", Class::Question, false),
];

const fn bridge_tool_names() -> [&'static str; 9] {
    let mut names = [""; 9];
    let mut count = 0;
    let mut index = 0;
    while index < PI_TOOLS.len() {
        if PI_TOOLS[index].2 {
            assert!(count < names.len(), "too many Demi bridge tools");
            names[count] = PI_TOOLS[index].0;
            count += 1;
        }
        index += 1;
    }
    assert!(count == names.len(), "Demi bridge tool count changed");
    names
}

/// Native tools registered by the embedded Demi Pi extension.
pub const DEMI_BRIDGE_TOOL_NAMES: [&str; 9] = bridge_tool_names();

pub(crate) fn classify_pi(name: &str) -> Option<Class> {
    PI_TOOLS
        .iter()
        .find(|(tool, _, _)| *tool == name)
        .map(|(_, class, _)| *class)
}

/// How a tool call is shown: ACP kind, Demi's finer kind, a one-line title
/// and the files it touches.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolDesc {
    pub kind: ToolKind,
    pub extra: Option<ExtraToolKind>,
    pub title: String,
    pub locations: Vec<ToolCallLocation>,
}

const TITLE_MAX: usize = 80;

fn one_line(s: &str) -> String {
    let first = s.lines().next().unwrap_or("").trim();
    let mut out: String = first.chars().take(TITLE_MAX).collect();
    if out.len() < first.len() || s.trim().lines().nth(1).is_some() {
        out.push('…');
    }
    out
}

/// Shows `path` relative to `cwd` when it is inside it.
pub fn display_path(path: &str, cwd: &Path) -> String {
    match Path::new(path).strip_prefix(cwd) {
        Ok(rel) if rel.as_os_str().is_empty() => ".".into(),
        Ok(rel) => rel.display().to_string(),
        Err(_) => path.to_owned(),
    }
}

fn absolute(path: &str, cwd: &Path) -> PathBuf {
    let p = Path::new(path);
    if p.is_absolute() {
        p.to_owned()
    } else {
        cwd.join(p)
    }
}

/// Dispatch metadata is display-only: absent fields stay absent, never guessed as inherited.
fn dispatch_title(name: Option<&str>, model: Option<&str>, thinking: Option<&str>) -> String {
    let fields: Vec<_> = [
        name,
        model.map(|m| m.rsplit('/').next().unwrap_or(m)),
        thinking,
    ]
    .into_iter()
    .flatten()
    .filter(|s| !s.trim().is_empty())
    .map(one_line)
    .collect();
    if fields.is_empty() {
        "dispatch".into()
    } else {
        format!("dispatch {}", fields.join(" · "))
    }
}

/// Only the adapter knows the native Pi bridge's result shape. Normalize the returned
/// row's resolved selection into the title; keep the original result/content untouched.
pub(crate) fn pi_dispatch_result_title(result: &Value) -> Option<String> {
    let row: demi_protocol::agent::AgentRow =
        serde_json::from_value(result.get("details")?.get("row")?.clone()).ok()?;
    if row.name.trim().is_empty() {
        return None;
    }
    Some(dispatch_title(
        Some(&row.name),
        row.model.as_deref(),
        row.thinking.as_deref(),
    ))
}

/// Describes a Pi tool call from its name and (possibly partial) arguments.
pub fn describe_pi(name: &str, args: &Value, cwd: &Path) -> ToolDesc {
    let class = classify_pi(name);
    let s = |k: &str| args.get(k).and_then(Value::as_str);
    let path = s("path");
    let at = |p: &str| {
        let line = args.get("offset").and_then(Value::as_u64).map(|n| n as u32);
        vec![ToolCallLocation::new(absolute(p, cwd)).line(line)]
    };
    let (kind, extra, title, locations) = match class {
        Some(Class::Read) => {
            let p = path.unwrap_or(".");
            (
                ToolKind::Read,
                None,
                format!("{name} {}", display_path(p, cwd)),
                at(p),
            )
        }
        Some(Class::Search) => {
            let mut t = format!("{name} {}", one_line(s("pattern").unwrap_or("")));
            if let Some(p) = path {
                t.push_str(&format!(" in {}", display_path(p, cwd)));
            }
            (ToolKind::Search, None, t, Vec::new())
        }
        Some(Class::Edit | Class::Write) => {
            let p = path.unwrap_or("?");
            let locs = path.map(at).unwrap_or_default();
            (
                ToolKind::Edit,
                None,
                format!("{name} {}", display_path(p, cwd)),
                locs,
            )
        }
        Some(Class::Execute) => (
            ToolKind::Execute,
            None,
            format!("{name}: {}", one_line(s("command").unwrap_or(""))),
            Vec::new(),
        ),
        Some(Class::Fetch) => {
            let target = s("url").or_else(|| s("query")).unwrap_or("");
            (
                ToolKind::Fetch,
                None,
                format!("{name} {}", one_line(target)),
                Vec::new(),
            )
        }
        // Its expanded output is the agent row, kept verbatim, so it is not `Delegate`.
        Some(Class::Dispatch) => (
            ToolKind::Other,
            None,
            dispatch_title(s("name"), s("model"), s("thinking")),
            Vec::new(),
        ),
        Some(Class::Delegate) => {
            let who = s("agent").or_else(|| s("agent_id")).map(str::to_owned);
            let task = s("task").map(one_line);
            let t = match (who, task) {
                (Some(a), Some(t)) => format!("{name} {a}: {t}"),
                (Some(a), None) => format!("{name} {a}"),
                (None, Some(t)) => format!("{name}: {t}"),
                (None, None) => name.to_owned(),
            };
            (
                ToolKind::Other,
                Some(ExtraToolKind::Delegate),
                t,
                Vec::new(),
            )
        }
        Some(Class::Todo) => (
            ToolKind::Other,
            Some(ExtraToolKind::Todo),
            name.to_owned(),
            Vec::new(),
        ),
        Some(Class::Mcp) => {
            // The owner's `mcp` proxy: show the real tool for invoke-tool.
            let t = match s("action") {
                Some("invoke-tool") => format!("mcp {}", s("tool").unwrap_or("?")),
                Some(action) => {
                    let arg = s("server").or_else(|| s("search")).or_else(|| s("tool"));
                    arg.map_or_else(|| format!("mcp {action}"), |a| format!("mcp {action} {a}"))
                }
                None => "mcp".into(),
            };
            (ToolKind::Other, Some(ExtraToolKind::Mcp), t, Vec::new())
        }
        Some(Class::Question) => (
            ToolKind::Other,
            Some(ExtraToolKind::Question),
            name.to_owned(),
            Vec::new(),
        ),
        Some(Class::Other) | None => (ToolKind::Other, None, name.to_owned(), Vec::new()),
    };
    ToolDesc {
        kind,
        extra,
        title,
        locations,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn d(name: &str, args: Value) -> ToolDesc {
        describe_pi(name, &args, Path::new("/repo"))
    }

    #[test]
    fn pi_names_have_one_classification_and_bridge_allowlist_source() {
        assert_eq!(
            DEMI_BRIDGE_TOOL_NAMES,
            [
                "dispatch", "send", "agents", "stop", "remove", "wait", "result", "inbox",
                "answer",
            ]
        );
        for (name, expected) in [
            ("read", Class::Read),
            ("ls", Class::Read),
            ("grep", Class::Search),
            ("find", Class::Search),
            ("edit", Class::Edit),
            ("write", Class::Write),
            ("bash", Class::Execute),
            ("web_fetch", Class::Fetch),
            ("web_search", Class::Fetch),
            ("subagent", Class::Delegate),
            ("dispatch", Class::Dispatch),
            ("send", Class::Other),
            ("agents", Class::Other),
            ("stop", Class::Other),
            ("remove", Class::Other),
            ("wait", Class::Delegate),
            ("result", Class::Delegate),
            ("inbox", Class::Other),
            ("answer", Class::Other),
            ("todo", Class::Todo),
            ("mcp", Class::Mcp),
            ("ask_user_question", Class::Question),
        ] {
            assert_eq!(classify_pi(name), Some(expected), "{name}");
        }
        assert_eq!(classify_pi("unknown-tool"), None);

        let dispatch = d("dispatch", json!({"name": "scout"}));
        assert_eq!((dispatch.kind, dispatch.extra), (ToolKind::Other, None));
        let delegate = d("wait", json!({}));
        assert_eq!(
            (delegate.kind, delegate.extra),
            (ToolKind::Other, Some(ExtraToolKind::Delegate))
        );
        assert_eq!(d("write", json!({"path": "src/a.rs"})).kind, ToolKind::Edit);
    }

    #[test]
    fn titles_are_one_line_and_cwd_relative() {
        let r = d("read", json!({"path": "/repo/src/a.rs", "offset": 40}));
        assert_eq!(
            (r.kind, r.title.as_str()),
            (ToolKind::Read, "read src/a.rs")
        );
        assert_eq!(
            r.locations,
            [ToolCallLocation::new("/repo/src/a.rs").line(40)]
        );
        assert_eq!(
            d("edit", json!({"path": "src/b.rs"})).locations[0].path,
            PathBuf::from("/repo/src/b.rs")
        );
        assert_eq!(d("ls", json!({})).title, "ls .");
        assert_eq!(
            d("read", json!({"path": "/etc/hosts"})).title,
            "read /etc/hosts"
        );
        assert_eq!(
            d("grep", json!({"pattern": "fn main", "path": "/repo/src"})).title,
            "grep fn main in src"
        );
        assert_eq!(
            d("bash", json!({"command": "cargo test\necho done"})).title,
            "bash: cargo test…"
        );
        let long = d("bash", json!({"command": "x".repeat(200)})).title;
        assert_eq!(long.chars().count(), TITLE_MAX + "bash: ".len() + 1);
    }

    #[test]
    fn extra_kinds_and_mcp_unwrapping() {
        let m = d(
            "mcp",
            json!({"action": "invoke-tool", "tool": "linear/get_issue", "args": "{}"}),
        );
        assert_eq!(
            (m.kind, m.extra, m.title.as_str()),
            (
                ToolKind::Other,
                Some(ExtraToolKind::Mcp),
                "mcp linear/get_issue"
            )
        );
        assert_eq!(
            d("mcp", json!({"action": "search-tools", "search": "issue"})).title,
            "mcp search-tools issue"
        );
        assert_eq!(d("mcp", json!({"action": "status"})).title, "mcp status");
        assert_eq!(
            d(
                "subagent",
                json!({"agent": "scout", "task": "map the repo"})
            )
            .title,
            "subagent scout: map the repo"
        );
        assert_eq!(
            d("ask_user_question", json!({})).extra,
            Some(ExtraToolKind::Question)
        );
        let u = d("frobnicate", json!({"x": 1}));
        assert_eq!(
            (u.kind, u.extra, u.title.as_str()),
            (ToolKind::Other, None, "frobnicate")
        );
    }
}
