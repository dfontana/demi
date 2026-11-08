//! The renderer on real normalized input: the Pi codec's fixture snapshots
//! (`AgentEvent`s decoded from the S3 recordings) folded by the protocol's
//! transcript reducer, then laid out.
//! Regenerate goldens with `DEMI_UPDATE_SNAPSHOTS=1 cargo test -p demi-render`.

use std::fs;
use std::path::Path;

use crate::TranscriptView;
use crate::model::{ItemBody, ToolKind, ToolOut, ToolStatus};
use crate::view::Hit;
use demi_protocol::acp::{
    ContentBlock, SessionUpdate, TextContent, ToolCall, ToolCallContent, ToolCallStatus,
    ToolCallUpdate, ToolCallUpdateFields, ToolKind as AcpKind,
};
use demi_protocol::event::{AgentEvent, TranscriptEntry};
use demi_protocol::ids::Timestamp;
use demi_protocol::meta::{DemiMeta, ExtraToolKind};
use demi_protocol::transcript::Transcript;
use ratatui::text::Line;
use serde_json::Value;

fn plain(lines: &[Line<'_>]) -> String {
    lines
        .iter()
        .map(|l| {
            l.spans
                .iter()
                .map(|s| s.content.as_ref())
                .collect::<String>()
        })
        .map(|l| l.trim_end().to_owned())
        .collect::<Vec<_>>()
        .join("\n")
}

fn transcripts() -> Vec<(String, Vec<TranscriptEntry>)> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../demi-adapters/tests/snapshots/pi");
    let mut files: Vec<_> = fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    files.sort();
    assert_eq!(files.len(), 5);
    files
        .into_iter()
        .map(|p| {
            let mut t = Transcript::default();
            for (i, line) in fs::read_to_string(&p).unwrap().lines().enumerate() {
                let v: Value = serde_json::from_str(line).unwrap();
                if v.get("event").is_none() {
                    continue;
                }
                let ev: AgentEvent = serde_json::from_value(v["event"].clone()).unwrap();
                if let AgentEvent::Update(u) = ev {
                    t.apply(Timestamp(i as u64), &u);
                }
            }
            let name = p.file_stem().unwrap().to_string_lossy().into_owned();
            (name, t.entries().to_vec())
        })
        .collect()
}

#[test]
fn normalized_tool_classification_preserves_kinds_and_output_behavior() {
    for (acp_kind, extra, expected) in [
        (AcpKind::Read, None, ToolKind::Read),
        (AcpKind::Search, None, ToolKind::Search),
        (AcpKind::Edit, None, ToolKind::Edit),
        (AcpKind::Delete, None, ToolKind::Edit),
        (AcpKind::Move, None, ToolKind::Edit),
        (AcpKind::Execute, None, ToolKind::Execute),
        (AcpKind::Fetch, None, ToolKind::Fetch),
        (AcpKind::Other, None, ToolKind::Other),
        (
            AcpKind::Other,
            Some(ExtraToolKind::Delegate),
            ToolKind::Delegate,
        ),
        (AcpKind::Other, Some(ExtraToolKind::Todo), ToolKind::Todo),
        (AcpKind::Other, Some(ExtraToolKind::Mcp), ToolKind::Mcp),
        (
            AcpKind::Other,
            Some(ExtraToolKind::Question),
            ToolKind::Question,
        ),
        // Demi metadata takes precedence over the generic ACP kind.
        (
            AcpKind::Execute,
            Some(ExtraToolKind::Delegate),
            ToolKind::Delegate,
        ),
    ] {
        let mut meta = None;
        DemiMeta {
            tool_kind: extra,
            ..Default::default()
        }
        .write(&mut meta);
        let entry = TranscriptEntry {
            at: Timestamp(1),
            update: SessionUpdate::ToolCall(
                ToolCall::new("t", "tool params")
                    .kind(acp_kind)
                    .meta(meta)
                    .content(vec![ToolCallContent::from(ContentBlock::Text(
                        TextContent::new("**output**"),
                    ))]),
            ),
        };
        let item = crate::acp::item(0, 0, &entry);
        let ItemBody::Tool(tool) = item.body else {
            panic!("expected a tool");
        };
        assert_eq!(tool.kind, expected);
        match (&tool.output[0], expected) {
            (ToolOut::Terminal { text, .. }, ToolKind::Execute)
            | (ToolOut::Markdown(text), ToolKind::Delegate | ToolKind::Fetch)
            | (
                ToolOut::Text(text),
                ToolKind::Read
                | ToolKind::Search
                | ToolKind::Edit
                | ToolKind::Todo
                | ToolKind::Mcp
                | ToolKind::Question
                | ToolKind::Other,
            ) => {
                assert_eq!(text, "**output**");
            }
            _ => panic!("incorrect output classification for {expected:?}"),
        }
    }
}

#[test]
fn normalized_tool_statuses_map_to_the_supported_render_states() {
    for (acp_status, expected) in [
        (ToolCallStatus::Pending, ToolStatus::Pending),
        (ToolCallStatus::InProgress, ToolStatus::Running),
        (ToolCallStatus::Completed, ToolStatus::Done),
        (ToolCallStatus::Failed, ToolStatus::Failed),
    ] {
        let entry = TranscriptEntry {
            at: Timestamp(1),
            update: SessionUpdate::ToolCall(ToolCall::new("t", "tool").status(acp_status)),
        };
        let ItemBody::Tool(tool) = crate::acp::item(0, 0, &entry).body else {
            panic!("expected a tool");
        };
        assert_eq!(tool.status, expected);
    }
}

#[test]
fn recorded_pi_sessions_render_as_physical_rows_with_one_line_tools() {
    for (name, entries) in transcripts() {
        assert!(!entries.is_empty(), "{name}");
        let mut v = TranscriptView::from_entries(&entries);
        for width in [0usize, 1, 7, 20, 40, 80, 120] {
            let rows = v.layout(width).to_vec();
            for r in &rows {
                assert!(r.width() <= width, "{name} at {width}: {r:?}");
            }
            if width == 0 {
                continue;
            }
            // Every collapsed tool call is exactly one row.
            for y in 0..rows.len() {
                if let (Some(Hit::Tool(id)), Some(Hit::Tool(next))) = (v.hit(y), v.hit(y + 1)) {
                    assert_ne!(id, next, "{name} at {width}: tool {id} spans two rows");
                }
            }
        }
    }
}

#[test]
fn recorded_pi_sessions_match_golden_text() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/snapshots");
    let update = std::env::var_os("DEMI_UPDATE_SNAPSHOTS").is_some();
    fs::create_dir_all(&dir).unwrap();
    let mut stale = Vec::new();
    for (name, entries) in transcripts() {
        let mut v = TranscriptView::from_entries(&entries);
        let text = plain(v.layout(80)) + "\n";
        let path = dir.join(format!("{name}.txt"));
        if update {
            fs::write(&path, &text).unwrap();
        }
        if fs::read_to_string(&path).unwrap_or_default() != text {
            stale.push(name);
        }
    }
    assert!(
        stale.is_empty(),
        "stale {stale:?}; rerun with DEMI_UPDATE_SNAPSHOTS=1"
    );
}

#[test]
fn sync_rerenders_only_changed_entries() {
    let (_, mut entries) = transcripts()
        .into_iter()
        .find(|(n, _)| n == "pi-rpc-queue-abort")
        .unwrap();
    let mut v = TranscriptView::from_entries(&entries);
    let revs: Vec<u64> = v.items.iter().map(|i| i.rev).collect();
    let tool = entries
        .iter()
        .position(|e| matches!(e.update, SessionUpdate::ToolCall(_)))
        .expect("a tool call");
    if let SessionUpdate::ToolCall(t) = &mut entries[tool].update {
        t.update(ToolCallUpdateFields::new().status(ToolCallStatus::Failed));
    }
    let _ = ToolCallUpdate::new("unused", ToolCallUpdateFields::new());
    v.sync(&entries);
    for (i, item) in v.items.iter().enumerate() {
        let bumped = item.rev != revs[i];
        assert_eq!(bumped, i == tool, "item {i}");
    }
    // Appending keeps the existing items.
    entries.push(entries[0].clone());
    v.sync(&entries);
    assert_eq!(v.items.len(), revs.len() + 1);
}

#[test]
fn shorter_rehydrated_transcript_never_reuses_stale_cached_lines() {
    let mut all = transcripts();
    all.sort_by_key(|(_, entries)| entries.len());
    let (short, long) = (&all[0].1, &all[all.len() - 1].1);
    assert!(short.len() < long.len());
    let mut v = TranscriptView::from_entries(long);
    v.layout(80);
    v.sync(short);
    let fresh = plain(TranscriptView::from_entries(short).layout(80));
    assert_eq!(plain(v.layout(80)), fresh);
}
