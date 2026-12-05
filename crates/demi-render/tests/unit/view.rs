use super::*;
use crate::tests::plain_lines as plain;
use demi_protocol::acp::{
    ContentBlock, ContentChunk, MessageId, SessionUpdate, TextContent, ToolCall, ToolCallContent,
    ToolCallStatus,
};
use demi_protocol::ids::Timestamp;
use demi_protocol::meta::{
    DemiMeta, ExtraToolKind, Origin, ProjectReplyContext, ProjectResultProvenance,
};
use ratatui::style::{Color, Modifier};

fn view(bodies: Vec<ItemBody>) -> TranscriptView {
    TranscriptView::new(
        bodies
            .into_iter()
            .enumerate()
            .map(|(id, body)| Item {
                id: id as ItemId,
                rev: 0,
                body,
            })
            .collect(),
    )
}

#[test]
fn layout_follows_revision_width_focus_and_expansion() {
    let reversed = |line: &Line<'_>| line.style.add_modifier.contains(Modifier::REVERSED);
    let mut v = view(vec![ItemBody::Thinking {
        text: "first\n\nsecond".into(),
    }]);
    let collapsed = v.layout(40).to_vec();
    assert_eq!(collapsed.len(), 1);
    assert!(!reversed(&collapsed[0]));
    v.focus_step(true, 10);
    let focused = v.layout(40).to_vec();
    assert!(reversed(&focused[0]));
    assert!(
        !focused[0].spans[0]
            .style
            .add_modifier
            .contains(Modifier::REVERSED)
    );

    v.toggle_focused();
    let expanded = v.layout(40).to_vec();
    assert!(expanded.len() > collapsed.len());
    assert!(reversed(&expanded[0]) && !expanded[1..].iter().any(reversed));
    v.items[0].body = ItemBody::Thinking {
        text: "changed".into(),
    };
    v.items[0].rev += 1;
    assert!(plain(v.layout(40)).join("\n").contains("changed"));

    for width in 0..=4 {
        assert!(v.layout(width).iter().all(|line| line.width() <= width));
        if width == 0 {
            assert_eq!(v.hit(0), None);
        } else {
            assert_eq!(v.hit(0), Some(Hit::Tool(0)));
        }
    }
    v.focused = None;
    v.expanded.clear();
    assert_eq!(plain(v.layout(40)), ["  changed"]);
    assert!(!reversed(&v.layout(40)[0]));
}

#[test]
fn cached_classes_preserve_owner_notice_spacing_and_block_hits() {
    let mut v = view(vec![
        ItemBody::User("owner".into()),
        ItemBody::Assistant("reply".into()),
        ItemBody::Notice {
            level: Level::Info,
            text: "notice".into(),
        },
        ItemBody::Thinking {
            text: "thought".into(),
        },
        ItemBody::Notice {
            level: Level::Warn,
            text: "warning".into(),
        },
        ItemBody::Mail("mail".into()),
        ItemBody::Assistant("answer".into()),
        ItemBody::User("next".into()),
        ItemBody::User("last".into()),
    ]);
    let expected = [
        "owner",
        "",
        "reply",
        "· notice",
        "",
        "  thought",
        "· warning",
        "  mail",
        "",
        "answer",
        "",
        "next",
        "",
        "last",
    ];
    assert_eq!(plain(v.layout(40)), expected);
    for row in [1, 4, 8, 10, 12] {
        assert_eq!(v.hit(row), None);
        assert!(!v.click(row));
    }
    assert_eq!(v.hit(3), Some(Hit::Item(2)));
    assert_eq!(v.hit(5), Some(Hit::Tool(3)));
    assert_eq!(v.hit(7), Some(Hit::Tool(5)));
    assert_eq!(v.hit(13), Some(Hit::Item(8)));
    v.scroll = 5;
    assert_eq!(v.hit(0), Some(Hit::Tool(3)));
    v.focus_step(true, 3);
    assert_eq!(v.focused, Some(3));
    v.focus_step(true, 3);
    assert_eq!(v.focused, Some(5));
    assert!(v.click(0));
    assert!(v.expanded.contains(&3));
    assert_eq!(v.hit(usize::MAX), None);
}

#[test]
fn full_item_extents_are_nonempty_and_viewport_relative() {
    let mut v = view(vec![
        ItemBody::User("start".into()),
        ItemBody::Assistant("one\n\ntwo".into()),
        ItemBody::Assistant("last".into()),
    ]);
    assert_eq!(plain(v.layout(20)), ["start", "", "one", "", "two", "last"]);
    assert_eq!(v.fully_visible_items(4).collect::<Vec<_>>(), [(0, 0..1)]);
    v.scroll = 1;
    assert_eq!(v.fully_visible_items(4).collect::<Vec<_>>(), [(1, 1..4)]);
    v.scroll = 3;
    assert_eq!(v.fully_visible_items(3).collect::<Vec<_>>(), [(2, 2..3)]);
    assert_eq!(v.fully_visible_items(0).count(), 0);
    v.layout(0);
    assert_eq!(v.fully_visible_items(20).count(), 0);
}

fn lane() -> ProjectResultProvenance {
    ProjectResultProvenance {
        root_id: AgentId::from("director"),
        lead_id: AgentId::from("lead"),
    }
}

fn msg(user: bool, id: &str, text: &str, meta: DemiMeta) -> TranscriptEntry {
    let mut c = ContentChunk::new(ContentBlock::Text(TextContent::new(text)))
        .message_id(MessageId::new(id.to_owned()));
    meta.write(&mut c.meta);
    TranscriptEntry {
        at: Timestamp(1),
        update: if user {
            SessionUpdate::UserMessageChunk(c)
        } else {
            SessionUpdate::AgentMessageChunk(c)
        },
    }
}

fn result_text(text: &str) -> String {
    format!(
        "<agent-result id=\"lead\" name=\"Old Name\" turn=\"4\" status=\"done\">\n{text}\n</agent-result>"
    )
}

fn source(id: &str, text: &str) -> TranscriptEntry {
    msg(
        true,
        id,
        &result_text(text),
        DemiMeta {
            origin: Some(Origin::Demi),
            project_result: Some(lane()),
            ..Default::default()
        },
    )
}

fn reply(id: &str, source_id: &str, text: &str) -> TranscriptEntry {
    msg(
        false,
        id,
        text,
        DemiMeta {
            project_reply_to: Some(ProjectReplyContext {
                project: lane(),
                source_id: source_id.into(),
            }),
            ..Default::default()
        },
    )
}

fn tool(name: &str, output: &str, verified_wait: bool) -> TranscriptEntry {
    let mut meta = None;
    DemiMeta {
        project_result: verified_wait.then(lane),
        tool_kind: matches!(name, "wait" | "result").then_some(ExtraToolKind::Delegate),
        ..Default::default()
    }
    .write(&mut meta);
    TranscriptEntry {
        at: Timestamp(1),
        update: SessionUpdate::ToolCall(
            ToolCall::new(format!("tool-{name}"), name)
                .name(name)
                .status(ToolCallStatus::Completed)
                .content(vec![ToolCallContent::from(ContentBlock::Text(
                    TextContent::new(output),
                ))])
                .meta(meta),
        ),
    }
}

fn general(v: &mut TranscriptView, director: &str, lead: &str, raw: bool) {
    let ProjectResultProvenance { root_id, lead_id } = lane();
    v.general_scope(Some((
        &root_id,
        director,
        [(lead_id, lead.to_owned())].into(),
        raw,
    )));
}

fn extent(v: &TranscriptView, id: ItemId) -> std::ops::Range<usize> {
    v.fully_visible_items(usize::MAX)
        .find(|(i, _)| *i == id)
        .unwrap()
        .1
}

fn rail(v: &TranscriptView, id: ItemId) -> Option<Color> {
    v.rows[extent(v, id).start]
        .spans
        .first()
        .and_then(|s| s.style.fg)
}

#[test]
fn general_projects_full_body_with_typed_prefix_shared_rail_and_clean_copy() {
    let entries = [
        source(
            "u1",
            "**A real** first line.\n\nAnd a second long line with 界 and\u{1b} controls.",
        ),
        reply("a1", "u1", "Director's take."),
        source("u2", "A second project turn."),
        reply("a2", "u2", "Another response."),
        source("u3", "A third project turn."),
        reply(
            "a3",
            "u1",
            "A later reply to the first, not the last, source.",
        ),
    ];
    let mut v = TranscriptView::from_entries(&entries);
    general(&mut v, "Demi", "Atlas", false);
    let text = plain(v.layout(22)).join("\n");
    assert!(text.contains("│ Atlas\n│ A real first line."), "{text}");
    assert!(text.contains("│ Demi · re Atlas"), "{text}");
    assert!(!text.contains("Old Name") && !text.contains("<agent-result"));
    assert!(!text.contains("**") && !text.contains('\u{1b}'));
    let foam = Some(Color::Rgb(86, 148, 159));
    let love = Some(Color::Rgb(180, 99, 122));
    assert_eq!(rail(&v, 0), foam);
    assert_eq!(rail(&v, 1), foam);
    assert_eq!(rail(&v, 2), love);
    assert_eq!(rail(&v, 3), love);
    assert_eq!(rail(&v, 4), foam);
    assert_eq!(rail(&v, 5), foam);
    let src = extent(&v, 0);
    let label = &v.rows[src.start];
    assert_eq!(label.spans[1].style.fg, foam);
    assert_ne!(label.spans[1].style.fg, theme::TOOL_NAME.fg);
    assert!(
        v.rows[src.clone()]
            .iter()
            .all(|row| row.spans[0].style.fg == foam)
    );
    assert!(
        v.rows[src.clone()]
            .iter()
            .any(|row| row.to_string() == "│ ")
    );
    let copy = v.visible_copy_rows(100);
    assert!(copy[src.start].cells.is_empty());
    assert!(copy[src.start + 1].contains(2) && !copy[src.start + 1].contains(0));
    assert_eq!(
        crate::selection::selected_text(copy, (src.start, 0), (src.end - 1, 22)),
        "A real first line.\n\nAnd a second long line with 界 and controls."
    );
    assert_eq!(v.hit(src.end - 1), Some(Hit::Item(0)));
    assert!(!v.click(src.start));
    for width in 0..=24 {
        assert!(
            v.layout(width).iter().all(|row| row.width() <= width),
            "width {width}"
        );
    }
}

#[test]
fn general_keeps_mail_not_generic_machinery_and_preserves_raw_inspection() {
    let source_text = "Completed with a result.\n\nMore source detail.";
    let entries = [
        msg(
            true,
            "human",
            &result_text("Raw owner quote"),
            DemiMeta {
                origin: Some(Origin::Human),
                ..Default::default()
            },
        ),
        TranscriptEntry {
            at: Timestamp(1),
            update: SessionUpdate::AgentThoughtChunk(ContentChunk::new(ContentBlock::Text(
                TextContent::new("private thought"),
            ))),
        },
        tool("read", "generic output", false),
        tool(
            "wait",
            &result_text("Verified wait body.\n\nAnother paragraph."),
            true,
        ),
        reply("aw", "tool-wait", "A reply to wait."),
        source("up", source_text),
        msg(
            true,
            "legacy",
            &result_text("Unverified legacy result."),
            DemiMeta::default(),
        ),
        msg(
            true,
            "sent",
            "<agent-message from=\"Other\" id=\"same\">\nAgent correspondence.\n</agent-message>",
            DemiMeta::default(),
        ),
        tool("result", "Legacy · turn 8 · done\nRetrieved text", false),
        tool(
            "wait",
            &format!(
                "The owner sent you a message; respond soon.\n\n{}",
                result_text("Mixed native wait detail")
            ),
            false,
        ),
        tool("wait", "Nothing settled yet.", false),
    ];
    let mut v = TranscriptView::from_entries(&entries);
    general(&mut v, "Demi", "Atlas", false);
    let quiet = plain(v.layout(90)).join("\n");
    assert!(
        quiet.contains("status=\"done\">\nRaw owner quote"),
        "{quiet}"
    );
    assert!(quiet.contains("│ Verified wait body.") && quiet.contains("│ Another paragraph."));
    assert!(quiet.contains("│ More source detail.") && quiet.contains("Demi · re Atlas"));
    assert!(quiet.contains("Unverified legacy result.") && quiet.contains("Agent correspondence."));
    assert!(quiet.contains("result ✓") && quiet.contains("wait ✓"));
    assert!(
        !quiet.contains("Nothing settled yet.")
            && !quiet.contains("private thought")
            && !quiet.contains("generic output")
    );
    assert_eq!(rail(&v, 3), rail(&v, 4));
    assert_eq!(v.hit(extent(&v, 3).start), Some(Hit::Item(3)));
    for id in [6, 7, 8, 9] {
        let row = extent(&v, id).start;
        assert!(v.click(row), "{id}");
        v.layout(90);
    }
    let quiet_expanded = v.visible_copy_rows(100);
    for (id, expected) in [(8, "Retrieved text"), (9, "Mixed native wait detail")] {
        let range = extent(&v, id);
        let copied =
            crate::selection::selected_text(quiet_expanded, (range.start, 0), (range.end - 1, 90));
        assert!(copied.contains(expected), "{copied}");
    }

    general(&mut v, "Demi", "Atlas", true);
    let raw = plain(v.layout(90)).join("\n");
    assert!(raw.contains("private thought") && raw.contains("generic output"));
    assert!(raw.contains("done · turn 4 — Completed with a result."));
    assert!(!raw.contains("More source detail."));
    assert_eq!(
        v.fully_visible_items(100)
            .map(|(id, _)| id)
            .collect::<Vec<_>>(),
        (0..entries.len() as ItemId).collect::<Vec<_>>()
    );
    for (id, body) in [(3, "Another paragraph."), (5, "More source detail.")] {
        assert!(v.click(extent(&v, id).start));
        let text = plain(v.layout(55)).join("\n");
        assert!(
            text.contains(body) && text.contains("│ <agent-result"),
            "{text}"
        );
    }
    general(&mut v, "Demi", "Atlas", false);
    let quiet_again = plain(v.layout(55)).join("\n");
    assert!(!quiet_again.contains("│ <agent-result") && v.focused.is_none());
    general(&mut v, "Demi", "Atlas", true);
    assert!(
        plain(v.layout(55))
            .join("\n")
            .contains("│ More source detail.")
    );
}

#[test]
fn reply_matches_exact_earlier_live_source_or_stays_neutral_without_history() {
    let entries = [
        reply("before", "u1", "Before its alleged source"),
        source("u1", "First"),
        reply("ok", "u1", "Confirmed"),
        reply("gap", "absent", "Source outside page"),
    ];
    let mut v = TranscriptView::from_entries(&entries);
    general(&mut v, "Demi", "Atlas", false);
    v.layout(60);
    assert_eq!(rail(&v, 0), None);
    assert_eq!(rail(&v, 1), rail(&v, 2));
    assert_eq!(rail(&v, 3), theme::MUTED.fg);
    assert!(
        v.rows[extent(&v, 3).start]
            .to_string()
            .contains("Demi · re Atlas")
    );

    general(&mut v, "Director Renamed", "Atlas Renamed", false);
    let text = plain(v.layout(60)).join("\n");
    assert!(text.contains("Director Renamed · re Atlas Renamed") && !text.contains("Demi · re"));
    v.general_scope(Some((
        &AgentId::from("another-root"),
        "Other",
        [(lane().lead_id, "Atlas".to_owned())].into(),
        false,
    )));
    assert!(!plain(v.layout(60)).join("\n").contains(" · re "));
    general(&mut v, "Demi", "Atlas", false);
    // Revising only the source also invalidates the unchanged cached reply.
    let mut replaced = entries.to_vec();
    replaced[1] = msg(true, "u1", "Legacy now", DemiMeta::default());
    v.sync(&replaced);
    v.layout(60);
    assert_ne!(rail(&v, 1), Some(Color::Rgb(86, 148, 159)));
    assert_eq!(rail(&v, 2), theme::MUTED.fg);

    replaced[1] = msg(
        true,
        "u1",
        "Different project",
        DemiMeta {
            origin: Some(Origin::Demi),
            project_result: Some(ProjectResultProvenance {
                lead_id: AgentId::from("different-lead"),
                ..lane()
            }),
            ..Default::default()
        },
    );
    v.sync(&replaced);
    v.layout(60);
    assert_eq!(rail(&v, 2), None);
    v.general_scope(None);
    assert!(!plain(v.layout(60)).join("\n").contains(" · re "));
}

#[test]
fn duplicate_sources_leave_one_native_reply_and_no_false_group() {
    let entries = [
        source("same", "First matching body"),
        reply("reply", "same", "One director reply"),
        source("same", "Other matching body"),
    ];
    let mut v = TranscriptView::from_entries(&entries);
    general(&mut v, "Demi", "Atlas", false);
    let text = plain(v.layout(60)).join("\n");
    assert_eq!(text.matches("One director reply").count(), 1);
    assert_eq!(text.matches("First matching body").count(), 1);
    assert_eq!(text.matches("Other matching body").count(), 1);
    assert!(!text.contains("Demi · re"));
    assert_eq!(rail(&v, 1), None);
}

#[test]
fn empty_or_control_only_general_names_have_safe_fallbacks_after_rename() {
    let mut v = TranscriptView::from_entries(&[source("u", "Body"), reply("a", "u", "Reply")]);
    general(&mut v, "Planning", "Old Atlas", false);
    assert!(
        plain(v.layout(60))
            .join("\n")
            .contains("Planning · re Old Atlas")
    );
    general(&mut v, "\u{1b}\n\t ", "\u{202e}\u{2028}\n ", false);
    let text = plain(v.layout(60)).join("\n");
    assert!(text.contains("│ Project lead\n│ Body"));
    assert!(text.contains("│ Demi · re Project lead\n│ Reply"));
    assert!(!text.contains("Old Atlas") && !text.contains(['\u{1b}', '\u{202e}', '\u{2028}']));
    assert_eq!(rail(&v, 0), rail(&v, 1));
    general(&mut v, "Plan\u{061c}ning", "At\u{200f}las", false);
    assert!(
        plain(v.layout(60))
            .join("\n")
            .contains("Plan�ning · re At�las")
    );
}

#[test]
fn cached_image_placements_survive_reflatten_and_clear_at_zero_width() {
    // The adapter fixture's 1×1 PNG: no file or terminal access.
    let mut v = view(vec![
        ItemBody::Image(crate::model::Image {
            mime: "image/png".into(),
            data: "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==".into(),
        }),
        ItemBody::Assistant("reply".into()),
    ]);
    v.graphics = Some(Kitty::default());
    v.layout(40);
    let image = v.visible_images(1).pop().unwrap();
    assert_eq!(v.image_ids(), [image.id].into());
    assert_eq!(v.hit(0), Some(Hit::Item(0)));
    v.items[1].rev += 1;
    v.layout(40);
    assert!(Arc::ptr_eq(&image, &v.visible_images(1)[0]));
    v.scroll = 1;
    assert!(v.visible_images(1).is_empty());
    assert_eq!(v.image_ids(), [image.id].into());
    assert!(v.layout(0).is_empty());
    assert!(v.visible_images(10).is_empty());
    assert!(v.image_ids().is_empty());
    v.scroll = 0;
    v.layout(40);
    assert!(Arc::ptr_eq(&image, &v.visible_images(1)[0]));
    v.graphics = None;
    assert_eq!(plain(v.layout(40)), ["[image: image/png 1×1]", "reply"]);
    assert!(v.image_ids().is_empty());
}

#[test]
fn sync_replacement_and_shrink_cannot_reuse_old_lines_or_hits() {
    let entry = |text: &str| TranscriptEntry {
        at: Timestamp(1),
        update: SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::Text(
            TextContent::new(text),
        ))),
    };
    let mut v = TranscriptView::from_entries(&[entry("old"), entry("tail")]);
    assert_eq!(plain(v.layout(40)), ["old", "tail"]);
    v.sync(&[entry("replacement"), entry("tail")]);
    assert_eq!(plain(v.layout(40)), ["replacement", "tail"]);
    v.sync(&[entry("short")]);
    assert_eq!(plain(v.layout(40)), ["short"]);
    assert_eq!(v.hit(0), Some(Hit::Item(0)));
    assert_eq!(v.hit(1), None);
    v.sync(&[]);
    assert!(v.layout(40).is_empty());
    assert_eq!(v.hit(0), None);
}
