//! The renderer on real normalized input: the Pi codec's fixture snapshots
//! (`AgentEvent`s decoded from the S3 recordings) folded by the protocol's
//! transcript reducer, then laid out.
//! Regenerate goldens with `DEMI_UPDATE_SNAPSHOTS=1 cargo test -p demi-render`.

use std::fs;
use std::path::Path;

use super::plain_lines;
use crate::TranscriptView;
use crate::model::{ItemBody, ToolKind, ToolOut};
use crate::view::Hit;
use demi_protocol::acp::{
    ContentBlock, SessionUpdate, TextContent, ToolCall, ToolCallContent, ToolKind as AcpKind,
};
use demi_protocol::event::{AgentEvent, TranscriptEntry};
use demi_protocol::ids::Timestamp;
use demi_protocol::meta::{DemiMeta, ExtraToolKind};
use demi_protocol::transcript::Transcript;
use serde_json::Value;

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
        (AcpKind::Execute, None, ToolKind::Execute),
        (AcpKind::Fetch, None, ToolKind::Prose),
        // Demi metadata takes precedence over the generic ACP kind.
        (
            AcpKind::Execute,
            Some(ExtraToolKind::Delegate),
            ToolKind::Prose,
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
            (ToolOut::Terminal(text), ToolKind::Execute)
            | (ToolOut::Markdown(text), ToolKind::Prose)
            | (ToolOut::Text(text), ToolKind::Read | ToolKind::Search | ToolKind::Other) => {
                assert_eq!(text, "**output**");
            }
            _ => panic!("incorrect output classification for {expected:?}"),
        }
    }
}

#[test]
fn recorded_pi_sessions_render_as_physical_rows_with_one_line_tools() {
    for (name, entries) in transcripts() {
        assert!(!entries.is_empty(), "{name}");
        let mut v = TranscriptView::from_entries(&entries);
        for width in [0usize, 1, 7, 20, 40, 80, 120] {
            let rows = v.snapshot_lines(width);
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
        let text = plain_lines(&v.snapshot_lines(80))
            .iter()
            .map(|l| l.trim_end())
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";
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
