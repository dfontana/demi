//! Normalized transcript entries (ACP `SessionUpdate`s plus `_meta.demi`)
//! to render items. This is the only module that knows ACP shapes; the
//! rest of the renderer draws [`Item`]s.

use demi_protocol::acp::{
    CompactionStatus, ContentBlock, NoticeSeverity, PlanEntryStatus, SessionUpdate, ToolCall,
    ToolCallContent, ToolCallStatus, ToolKind as AcpKind,
};
use demi_protocol::event::TranscriptEntry;
use demi_protocol::meta::{DemiMeta, ExtraToolKind, Origin, ProjectReplyContext};

use crate::model::{Image, Item, ItemBody, ItemId, Level, Tool, ToolKind, ToolOut, ToolStatus};
use crate::project::Activity;

fn text(b: &ContentBlock) -> String {
    match b {
        ContentBlock::Text(t) => t.text.clone(),
        ContentBlock::Image(_) => "[image]".into(),
        _ => "[content]".into(),
    }
}

fn image(b: &ContentBlock) -> Option<Image> {
    match b {
        ContentBlock::Image(i) => Some(Image {
            mime: i.mime_type.clone(),
            data: i.data.clone(),
        }),
        _ => None,
    }
}

fn kind(t: &ToolCall) -> ToolKind {
    match DemiMeta::read(t.meta.as_ref()).tool_kind {
        Some(ExtraToolKind::Delegate) => return ToolKind::Prose,
        Some(_) => return ToolKind::Other,
        None => {}
    }
    match t.kind {
        AcpKind::Read => ToolKind::Read,
        AcpKind::Search => ToolKind::Search,
        AcpKind::Execute => ToolKind::Execute,
        AcpKind::Fetch => ToolKind::Prose,
        _ => ToolKind::Other,
    }
}

/// `name params` from the adapter's one-line title (`read src/a.rs`,
/// `bash: cargo test`); a title that is just the name has no params.
fn name_and_params(t: &ToolCall) -> (String, String) {
    let title = t.title.trim();
    match title.split_once(' ') {
        Some((name, rest)) => (
            name.trim_end_matches(':').to_owned(),
            rest.trim().to_owned(),
        ),
        None if !title.is_empty() => (title.to_owned(), String::new()),
        None => (
            t.name.clone().unwrap_or_else(|| "tool".into()),
            String::new(),
        ),
    }
}

fn tool(t: &ToolCall) -> Tool {
    let meta = DemiMeta::read(t.meta.as_ref());
    let kind = kind(t);
    let (name, params) = name_and_params(t);
    let status = match t.status {
        ToolCallStatus::Pending => ToolStatus::Pending,
        ToolCallStatus::InProgress => ToolStatus::Running,
        ToolCallStatus::Completed => ToolStatus::Done,
        ToolCallStatus::Failed => ToolStatus::Failed,
        _ => ToolStatus::Pending,
    };
    let output = t
        .content
        .iter()
        .filter_map(|c| match c {
            ToolCallContent::Diff(d) => Some(ToolOut::Diff {
                path: d.path.clone(),
                old: d.old_text.clone(),
                new: d.new_text.clone(),
            }),
            ToolCallContent::Content(c) => {
                if let Some(img) = image(&c.content) {
                    return Some(ToolOut::Image(img));
                }
                let s = text(&c.content);
                Some(if kind == ToolKind::Execute {
                    ToolOut::Terminal(s)
                } else if kind == ToolKind::Prose {
                    // Prose-producing tools (classified by the adapter), not arbitrary
                    // file/terminal data.
                    ToolOut::Markdown(s)
                } else {
                    ToolOut::Text(s)
                })
            }
            _ => None,
        })
        .collect();
    // The normalized title can already carry result metadata. Keep failures visible and
    // suppress only the duplicate successful summary when the adapter marks that title.
    let summary = (meta.tool_title_has_metadata == Some(true)
        && !params.is_empty()
        && status != ToolStatus::Failed)
        .then(String::new);
    Tool {
        name,
        kind,
        params,
        status,
        output,
        summary,
    }
}

fn body(u: &SessionUpdate) -> ItemBody {
    if let SessionUpdate::UserMessageChunk(c) | SessionUpdate::AgentMessageChunk(c) = u
        && let Some(img) = image(&c.content)
    {
        return ItemBody::Image(img);
    }
    match u {
        SessionUpdate::UserMessageChunk(c) => {
            let t = text(&c.content);
            if crate::markup::envelopes(&t).is_some() {
                ItemBody::Mail(t)
            } else {
                ItemBody::User(t)
            }
        }
        SessionUpdate::AgentMessageChunk(c) => ItemBody::Assistant(text(&c.content)),
        SessionUpdate::AgentThoughtChunk(c) => ItemBody::Thinking {
            text: text(&c.content),
        },
        SessionUpdate::ToolCall(t) => ItemBody::Tool(tool(t)),
        SessionUpdate::Plan(p) => {
            let md: Vec<String> = p
                .entries
                .iter()
                .map(|e| {
                    let mark = match e.status {
                        PlanEntryStatus::Completed => "[x]",
                        PlanEntryStatus::InProgress => "[~]",
                        _ => "[ ]",
                    };
                    format!("- {mark} {}", e.content)
                })
                .collect();
            ItemBody::Assistant(md.join("\n"))
        }
        SessionUpdate::Notice(n) => ItemBody::Notice {
            level: match n.severity {
                NoticeSeverity::Error => Level::Error,
                NoticeSeverity::Warning => Level::Warn,
                _ => Level::Info,
            },
            text: match &n.description {
                Some(d) if !d.is_empty() => format!("{}: {d}", n.title),
                _ => n.title.clone(),
            },
        },
        SessionUpdate::CompactionUpdate(c) => {
            let (level, text) = match c.status {
                CompactionStatus::InProgress => (Level::Info, "compacting context…".into()),
                CompactionStatus::Completed => (Level::Info, "context compacted".into()),
                CompactionStatus::Cancelled => (Level::Warn, "compaction cancelled".into()),
                _ => (Level::Error, "compaction failed".to_owned()),
            };
            ItemBody::Notice { level, text }
        }
        _ => ItemBody::Notice {
            level: Level::Info,
            text: "(unsupported entry)".into(),
        },
    }
}

/// Trust typed metadata on the normalized row, never a name or ID in the text.
pub(crate) fn project_activity(entry: &TranscriptEntry) -> Option<Activity> {
    match &entry.update {
        SessionUpdate::UserMessageChunk(c) if matches!(c.content, ContentBlock::Text(_)) => {
            let meta = DemiMeta::read(c.meta.as_ref());
            if matches!(meta.origin, Some(Origin::Human | Origin::Director)) {
                return Some(Activity::OwnerText);
            }
            let source_id = c.message_id.as_ref()?.to_string();
            if meta.origin != Some(Origin::Demi) || source_id.trim().is_empty() {
                return None;
            }
            let project = meta.project_result?;
            Some(Activity::Source(ProjectReplyContext { project, source_id }))
        }
        SessionUpdate::AgentMessageChunk(c) => {
            let context = DemiMeta::read(c.meta.as_ref()).project_reply_to?;
            (!context.source_id.trim().is_empty()).then_some(Activity::Reply(context))
        }
        SessionUpdate::ToolCall(t)
            if t.name.as_deref() == Some("wait") && t.status == ToolCallStatus::Completed =>
        {
            let source_id = t.tool_call_id.to_string();
            let project = DemiMeta::read(t.meta.as_ref()).project_result?;
            // The adapter attests the intact wait output. A nontextual or
            // missing body cannot be replaced by a label in this view.
            if source_id.trim().is_empty()
                || t.content.is_empty()
                || !t.content.iter().all(|part| {
                    matches!(part, ToolCallContent::Content(c)
                        if matches!(&c.content, ContentBlock::Text(t) if !t.text.trim().is_empty()))
                })
            {
                return None;
            }
            Some(Activity::Source(ProjectReplyContext { project, source_id }))
        }
        _ => None,
    }
}

/// One item per entry; the entry's index is its id (entries are only ever
/// appended or updated in place).
pub fn item(id: ItemId, rev: u64, entry: &TranscriptEntry) -> Item {
    Item {
        id,
        rev,
        body: body(&entry.update),
    }
}
