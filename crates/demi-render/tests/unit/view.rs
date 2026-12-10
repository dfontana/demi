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
    let collapsed = v.snapshot_lines(40);
    assert_eq!(collapsed.len(), 1);
    assert!(!reversed(&collapsed[0]));
    v.focus_step(true, 10);
    let focused = v.snapshot_lines(40);
    assert!(reversed(&focused[0]));
    assert!(
        !focused[0].spans[0]
            .style
            .add_modifier
            .contains(Modifier::REVERSED)
    );

    v.toggle_focused();
    let expanded = v.snapshot_lines(40);
    assert!(expanded.len() > collapsed.len());
    assert!(reversed(&expanded[0]) && !expanded[1..].iter().any(reversed));
    v.items[0].body = ItemBody::Thinking {
        text: "changed".into(),
    };
    v.items[0].rev += 1;
    assert!(plain(&v.snapshot_lines(40)).join("\n").contains("changed"));

    for width in 0..=4 {
        assert!(
            v.snapshot_lines(width)
                .iter()
                .all(|line| line.width() <= width)
        );
        if width == 0 {
            assert_eq!(v.hit(0), None);
        } else {
            assert_eq!(v.hit(0), Some(Hit::Tool(0)));
        }
    }
    v.focused = None;
    v.expanded.clear();
    assert_eq!(plain(&v.snapshot_lines(40)), ["  changed"]);
    assert!(!reversed(&v.snapshot_lines(40)[0]));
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
    assert_eq!(plain(&v.snapshot_lines(40)), expected);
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
    assert_eq!(
        plain(&v.snapshot_lines(20)),
        ["start", "", "one", "", "two", "last"]
    );
    assert_eq!(v.fully_visible_items(4).collect::<Vec<_>>(), [(0, 0..1)]);
    v.scroll = 1;
    assert_eq!(v.fully_visible_items(4).collect::<Vec<_>>(), [(1, 1..4)]);
    v.scroll = 3;
    assert_eq!(v.fully_visible_items(3).collect::<Vec<_>>(), [(2, 2..3)]);
    assert_eq!(v.fully_visible_items(0).count(), 0);
    v.prepare(0);
    assert_eq!(v.fully_visible_items(20).count(), 0);
}

#[test]
fn separator_before_an_empty_item_remains_a_physical_non_hit_row() {
    let mut view = view(vec![
        ItemBody::User("prompt".into()),
        ItemBody::Notice {
            level: Level::Info,
            text: String::new(),
        },
    ]);
    view.prepare(20);
    assert_eq!(view.max_scroll(1), 1);
    view.scroll = 1;
    assert_eq!(plain(&view.visible(1)), [""]);
    assert_eq!(view.hit(0), None);
    assert_eq!(view.fully_visible_items(1).count(), 0);
    let row = view.visible_copy_rows(1).next().unwrap();
    assert!(row.cells.is_empty() && row.text.is_empty() && row.newline);
}

#[test]
fn clipped_rows_and_provenance_share_the_last_prepared_placement() {
    let entry = |user, id, text| msg(user, id, text, DemiMeta::default());
    let mut view = TranscriptView::from_entries(&[
        entry(true, "prompt", "start"),
        entry(false, "first", "one\n\ntwo"),
        entry(false, "last", "last"),
    ]);
    view.prepare(20);
    view.scroll = 1; // Start on the synthetic separator.
    let lines = view.visible(4);
    assert_eq!(plain(&lines), ["", "one", "", "two"]);
    assert_eq!(view.hit(0), None);
    assert_eq!(view.hit(1), Some(Hit::Item(1)));
    assert_eq!(view.fully_visible_bodies(3).count(), 0);
    let (id, body) = view.fully_visible_bodies(4).next().unwrap();
    assert_eq!(id, 1);
    assert_eq!(body.rows, 1..4);
    assert_eq!(body.source_text(), "one\n\ntwo");
    let copy: Vec<_> = view.visible_copy_rows(4).cloned().collect();
    assert_eq!(
        crate::selection::selected_text(&copy, (0, 0), (3, 20)),
        "\none\n\ntwo"
    );

    view.reset_entries(&[entry(false, "new", "replacement")]);
    assert_eq!(view.layout_width(), None);
    assert_eq!(view.visible(4), lines);
    assert!(view.visible_copy_rows(4).eq(&copy));
    view.prepare(20);
    assert!(view.visible(4).is_empty());
    assert_eq!(view.visible_copy_rows(4).count(), 0);
    view.scroll = 0;
    assert_eq!(plain(&view.visible(4)), ["replacement"]);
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
    tool_with_id(&format!("tool-{name}"), name, output, verified_wait)
}

fn tool_with_id(id: &str, name: &str, output: &str, verified_wait: bool) -> TranscriptEntry {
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
            ToolCall::new(id.to_owned(), name)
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
    v.lines(extent(v, id).start, 1)[0]
        .spans
        .first()
        .and_then(|s| s.style.fg)
}

#[test]
fn general_projects_typed_attribution_with_distinct_child_and_direct_rails_and_clean_copy() {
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
    let rows = v.snapshot_lines(22);
    let text = plain(&rows).join("\n");
    assert!(text.contains("│ Atlas\n│ A real first line."), "{text}");
    assert!(text.contains("│ Demi · re Atlas"), "{text}");
    assert!(!text.contains("Old Name") && !text.contains("<agent-result"));
    assert!(!text.contains("**") && !text.contains('\u{1b}'));
    let foam = Some(Color::Rgb(86, 148, 159));
    let love = Some(Color::Rgb(180, 99, 122));
    let gray = Some(Color::Indexed(248));
    assert_eq!(rail(&v, 0), foam);
    assert_eq!(rail(&v, 1), gray);
    assert_eq!(rail(&v, 2), love);
    assert_eq!(rail(&v, 3), gray);
    assert_eq!(rail(&v, 4), foam);
    assert_eq!(rail(&v, 5), gray);
    let src = extent(&v, 0);
    let label = &rows[src.start];
    assert_eq!(label.spans[1].style.fg, foam);
    assert_ne!(label.spans[1].style.fg, theme::TOOL_NAME.fg);
    assert!(
        rows[src.clone()]
            .iter()
            .all(|row| row.spans[0].style.fg == foam)
    );
    assert!(rows[src.clone()].iter().any(|row| row.to_string() == "│ "));
    let copy: Vec<_> = v.visible_copy_rows(100).cloned().collect();
    assert!(copy[src.start].cells.is_empty());
    assert!(copy[src.start + 1].contains(2) && !copy[src.start + 1].contains(0));
    assert_eq!(
        crate::selection::selected_text(&copy, (src.start, 0), (src.end - 1, 22)),
        "A real first line.\n\nAnd a second long line with 界 and controls."
    );
    assert_eq!(v.hit(src.end - 1), Some(Hit::Item(0)));
    assert!(!v.click(src.start));
    for width in 0..=24 {
        assert!(
            v.snapshot_lines(width)
                .iter()
                .all(|row| row.width() <= width),
            "width {width}"
        );
    }
}

#[test]
fn historical_labels_and_keys_require_exact_normalized_parent_sources() {
    let entries = [
        source("native", "Verified historical body."),
        reply("a1", "native", "Reply to the historical child."),
        msg(
            true,
            "lookalike",
            &result_text("Unwitnessed body."),
            DemiMeta::default(),
        ),
        reply(
            "a2",
            "lookalike",
            "Cannot bind to the unverified loaded input.",
        ),
        source("collision", "Ambiguous body."),
        msg(
            true,
            "collision",
            "Other part of the same ID.",
            DemiMeta::default(),
        ),
        reply("a3", "collision", "Cannot bind to an ambiguous ID."),
        msg(
            true,
            "wrong-parent",
            "Belongs elsewhere.",
            DemiMeta {
                origin: Some(Origin::Demi),
                project_result: Some(ProjectResultProvenance {
                    root_id: "peer".into(),
                    ..lane()
                }),
                ..Default::default()
            },
        ),
        msg(
            true,
            "self",
            "Not a child.",
            DemiMeta {
                origin: Some(Origin::Demi),
                project_result: Some(ProjectResultProvenance {
                    lead_id: lane().root_id,
                    ..lane()
                }),
                ..Default::default()
            },
        ),
        source("gap:input", "Incomplete journal body."),
        reply("gap:reply", "native", "Incomplete journal reply."),
        reply(
            "a4",
            "not-loaded",
            "Independent reply evidence survives unloaded history.",
        ),
    ];
    let mut v = TranscriptView::from_entries(&entries);
    // Deliberately pass stale states for the unverified inputs. The projection
    // independently fences those folds instead of hiding the native content.
    v.set_chat_blocks(HashMap::from([
        (0, true),
        (2, true),
        (4, true),
        (5, true),
        (7, true),
        (8, true),
        (9, true),
    ]));
    let parent = lane().root_id;
    for all in [false, true] {
        v.general_scope(Some((&parent, "Demi", HashMap::new(), all)));
        let keys: Vec<_> = v
            .child_source_keys(&parent)
            .map(|(id, key)| (id, key.id.as_str()))
            .collect();
        assert_eq!(keys, [(0, "native")]);
        let rows = plain(&v.snapshot_lines(100)).join("\n");
        assert!(rows.contains("Read · Child lead"), "{rows}");
        assert!(
            !rows.contains("Verified historical body.") && !rows.contains("Read · Old Name"),
            "{rows}"
        );
        assert_eq!(rows.matches("Demi · re Child lead").count(), 2, "{rows}");
        for visible in [
            "Unwitnessed body.",
            "Ambiguous body.",
            "Belongs elsewhere.",
            "Not a child.",
            "Incomplete journal body.",
        ] {
            assert!(rows.contains(visible), "{rows}");
        }
        assert_eq!(
            v.chat_indicators().map(|(id, _, _)| id).collect::<Vec<_>>(),
            [0]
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
        tool_with_id(
            "mixed-wait",
            "wait",
            &format!(
                "The owner sent you a message; respond soon.\n\n{}",
                result_text("Mixed native wait detail")
            ),
            false,
        ),
        tool_with_id("empty-wait", "wait", "Nothing settled yet.", false),
    ];
    let mut v = TranscriptView::from_entries(&entries);
    general(&mut v, "Demi", "Atlas", false);
    let quiet = plain(&v.snapshot_lines(90)).join("\n");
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
    assert_eq!(rail(&v, 3), Some(Color::Rgb(86, 148, 159)));
    assert_eq!(rail(&v, 4), Some(Color::Indexed(248)));
    assert_eq!(v.hit(extent(&v, 3).start), Some(Hit::Item(3)));
    assert!(!v.click(extent(&v, 7).start)); // Unknown-origin agent-message stays literal.
    for id in [6, 8, 9] {
        let row = extent(&v, id).start;
        assert!(v.click(row), "{id}");
        v.prepare(90);
    }
    let quiet_expanded: Vec<_> = v.visible_copy_rows(100).cloned().collect();
    for (id, expected) in [(8, "Retrieved text"), (9, "Mixed native wait detail")] {
        let range = extent(&v, id);
        let copied =
            crate::selection::selected_text(&quiet_expanded, (range.start, 0), (range.end - 1, 90));
        assert!(copied.contains(expected), "{copied}");
    }

    general(&mut v, "Demi", "Atlas", true);
    let raw = plain(&v.snapshot_lines(90)).join("\n");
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
        let text = plain(&v.snapshot_lines(55)).join("\n");
        assert!(
            text.contains(body) && text.contains("│ <agent-result"),
            "{text}"
        );
    }
    general(&mut v, "Demi", "Atlas", false);
    let quiet_again = plain(&v.snapshot_lines(55)).join("\n");
    assert!(!quiet_again.contains("│ <agent-result") && v.focused.is_none());
    general(&mut v, "Demi", "Atlas", true);
    assert!(
        plain(&v.snapshot_lines(55))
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
    let rows = v.snapshot_lines(60);
    assert_eq!(rail(&v, 0), Some(Color::Indexed(248)));
    assert!(!rows[extent(&v, 0).start].to_string().contains(" · re "));
    assert_eq!(rail(&v, 1), Some(Color::Rgb(86, 148, 159)));
    assert_eq!(rail(&v, 2), Some(Color::Indexed(248)));
    assert_eq!(rail(&v, 3), Some(Color::Indexed(248)));
    assert!(
        rows[extent(&v, 3).start]
            .to_string()
            .contains("Demi · re Atlas")
    );

    general(&mut v, "Director Renamed", "Atlas Renamed", false);
    let text = plain(&v.snapshot_lines(60)).join("\n");
    assert!(text.contains("Director Renamed · re Atlas Renamed") && !text.contains("Demi · re"));
    v.general_scope(Some((
        &AgentId::from("another-root"),
        "Other",
        [(lane().lead_id, "Atlas".to_owned())].into(),
        false,
    )));
    assert!(!plain(&v.snapshot_lines(60)).join("\n").contains(" · re "));
    general(&mut v, "Demi", "Atlas", false);
    // Revising only the source also invalidates the unchanged cached reply.
    let mut replaced = entries.to_vec();
    replaced[1] = msg(true, "u1", "Legacy now", DemiMeta::default());
    v.sync_entries(&replaced, &HashSet::from([1]));
    v.prepare(60);
    assert_ne!(rail(&v, 1), Some(Color::Rgb(86, 148, 159)));
    assert_eq!(rail(&v, 2), Some(Color::Indexed(248)));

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
    v.sync_entries(&replaced, &HashSet::from([1]));
    let rows = v.snapshot_lines(60);
    assert_eq!(rail(&v, 2), Some(Color::Indexed(248)));
    assert!(!rows[extent(&v, 2).start].to_string().contains(" · re "));
    v.general_scope(None);
    assert!(!plain(&v.snapshot_lines(60)).join("\n").contains(" · re "));
}

#[test]
fn duplicate_sources_leave_one_native_reply_and_no_false_group() {
    let entries = [
        source("same", "First matching body"),
        reply("reply", "same", "One director reply"),
        source("same", "Other matching body"),
    ];
    let mut v = TranscriptView::from_entries(&entries[..2]);
    general(&mut v, "Demi", "Atlas", false);
    assert!(
        plain(&v.snapshot_lines(60))
            .join("\n")
            .contains("Demi · re Atlas")
    );
    v.sync_entries(&entries, &HashSet::new());
    let text = plain(&v.snapshot_lines(60)).join("\n");
    assert_eq!(text.matches("One director reply").count(), 1);
    assert_eq!(text.matches("First matching body").count(), 1);
    assert_eq!(text.matches("Other matching body").count(), 1);
    assert!(!text.contains("Demi · re"));
    assert_eq!(rail(&v, 1), Some(Color::Indexed(248)));
}

#[test]
fn empty_or_control_only_general_names_have_safe_fallbacks_after_rename() {
    let mut v = TranscriptView::from_entries(&[source("u", "Body"), reply("a", "u", "Reply")]);
    general(&mut v, "Planning", "Old Atlas", false);
    assert!(
        plain(&v.snapshot_lines(60))
            .join("\n")
            .contains("Planning · re Old Atlas")
    );
    general(&mut v, "\u{1b}\n\t ", "\u{202e}\u{2028}\n ", false);
    let text = plain(&v.snapshot_lines(60)).join("\n");
    assert!(text.contains("│ Project lead\n│ Body"));
    assert!(text.contains("│ Demi · re Project lead\n│ Reply"));
    assert!(!text.contains("Old Atlas") && !text.contains(['\u{1b}', '\u{202e}', '\u{2028}']));
    assert_eq!(rail(&v, 0), Some(Color::Rgb(86, 148, 159)));
    assert_eq!(rail(&v, 1), Some(Color::Indexed(248)));
    general(&mut v, "Plan\u{061c}ning", "At\u{200f}las", false);
    assert!(
        plain(&v.snapshot_lines(60))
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
    v.prepare(40);
    let image = v.visible_images(1).pop().unwrap();
    assert_eq!(v.image_ids(), [image.id].into());
    assert_eq!(v.hit(0), Some(Hit::Item(0)));
    v.items[1].rev += 1;
    v.prepare(40);
    assert!(Arc::ptr_eq(&image, &v.visible_images(1)[0]));
    v.scroll = 1;
    assert!(v.visible_images(1).is_empty());
    assert_eq!(v.image_ids(), [image.id].into());
    assert!(v.snapshot_lines(0).is_empty());
    assert!(v.visible_images(10).is_empty());
    assert!(v.image_ids().is_empty());
    v.scroll = 0;
    v.prepare(40);
    assert!(Arc::ptr_eq(&image, &v.visible_images(1)[0]));
    v.graphics = None;
    assert_eq!(
        plain(&v.snapshot_lines(40)),
        ["[image: image/png 1×1]", "reply"]
    );
    assert!(v.image_ids().is_empty());
}

#[test]
fn resetting_the_snapshot_cannot_reuse_old_lines_or_hits() {
    let entry = |text: &str| TranscriptEntry {
        at: Timestamp(1),
        update: SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::Text(
            TextContent::new(text),
        ))),
    };
    let mut v = TranscriptView::from_entries(&[entry("old"), entry("tail")]);
    assert_eq!(plain(&v.snapshot_lines(40)), ["old", "tail"]);
    let replacement = [entry("replacement"), entry("tail")];
    v.sync_entries(&replacement, &HashSet::from([0, 1]));
    assert_eq!(plain(&v.snapshot_lines(40)), ["replacement", "tail"]);
    assert_eq!(v.items[0].rev, 1);
    assert_eq!(
        v.items[1].rev, 0,
        "equivalent projected content stays cached"
    );
    v.reset_entries(&[entry("short")]);
    assert_eq!(plain(&v.snapshot_lines(40)), ["short"]);
    assert_eq!(v.hit(0), Some(Hit::Item(0)));
    assert_eq!(v.hit(1), None);
    v.reset_entries(&[]);
    assert!(v.snapshot_lines(40).is_empty());
    assert_eq!(v.hit(0), None);
}

#[test]
fn mapped_chat_blocks_fold_durably_and_click_only_selects() {
    use crate::model::{Tool, ToolKind, ToolOut, ToolStatus};

    let tool = |name: &str, body: &str| {
        ItemBody::Tool(Tool {
            name: name.into(),
            kind: ToolKind::Execute,
            params: String::new(),
            status: ToolStatus::Done,
            output: vec![ToolOut::Text(body.into())],
            summary: None,
        })
    };
    let mut v = view(vec![
        ItemBody::Assistant("short first line\n\nimportant second paragraph".into()),
        tool("delegate", "child tool one\nchild tool two"),
        tool("wait", "ordinary output one\nordinary output two"),
    ]);
    general(&mut v, "Parent", "Atlas", false);
    v.set_chat_blocks(HashMap::from([(0, true), (1, false)]));
    assert!(v.chat_block_is_selectable(0));
    assert!(v.chat_block_is_selectable(1));
    assert!(!v.chat_block_is_selectable(2));

    let folded = plain(&v.snapshot_lines(60)).join("\n");
    assert!(folded.contains("Read · Assistant"), "{folded}");
    assert!(!folded.contains("important second paragraph"), "{folded}");
    assert!(folded.contains("Unread · delegate"), "{folded}");
    assert!(folded.contains("child tool two"), "{folded}");
    assert!(!folded.contains("ordinary output two"), "{folded}");
    assert!(
        v.expanded.is_empty(),
        "chat fold state is not tool expansion"
    );

    let chat_before = v.chat_blocks.clone();
    assert!(v.click(0));
    assert_eq!(v.focused, Some(0));
    assert!(v.click(v.item_start(1).unwrap()));
    assert_eq!(v.focused, Some(1));
    assert_eq!(v.chat_blocks, chat_before, "click is not a receipt");
    assert!(
        v.expanded.is_empty(),
        "clicking a mapped tool only selects it"
    );
    v.toggle_focused();
    assert!(
        v.expanded.is_empty(),
        "Enter cannot locally expand mapped chat"
    );

    let ordinary_start = v.item_start(2).unwrap();
    assert!(v.click(ordinary_start));
    assert!(v.expanded.contains(&2), "unmapped tools keep local folding");

    v.set_chat_blocks(HashMap::from([(0, false), (1, true)]));
    let opened = plain(&v.snapshot_lines(60)).join("\n");
    assert!(opened.contains("Unread · Assistant"), "{opened}");
    assert!(opened.contains("important second paragraph"), "{opened}");
    assert!(opened.contains("Read · delegate"), "{opened}");
    assert!(!opened.contains("child tool two"), "{opened}");
    assert!(
        v.expanded.contains(&2),
        "ordinary tool state is independent"
    );
}

#[test]
fn tri_state_chat_keeps_unvisited_raw_tools_native_but_explicit_fold_is_heading_only() {
    let wait = tool("wait", "verified short body", true);
    let mut v = TranscriptView::from_entries(&[wait]);
    general(&mut v, "Parent", "Atlas", true);
    v.set_chat_blocks(HashMap::from([(0, None)]));
    assert!(v.chat_block_is_selectable(0));
    let untouched = plain(&v.snapshot_lines(80)).join("\n");
    assert!(untouched.contains("Unread · Atlas"), "{untouched}");
    assert!(untouched.contains("verified short body"), "{untouched}");

    v.set_chat_blocks(HashMap::from([(0, Some(false))]));
    let opened = plain(&v.snapshot_lines(80)).join("\n");
    assert!(opened.contains("Unread · Atlas"), "{opened}");
    assert!(opened.contains("verified short body"), "{opened}");

    v.set_chat_blocks(HashMap::from([(0, Some(true))]));
    let folded = plain(&v.snapshot_lines(80)).join("\n");
    assert_eq!(folded, "  wait ✓ \n│ Read · Atlas · wait result");
    assert!(!folded.contains("verified short body"));
}

#[test]
fn only_real_replies_get_rails_with_exact_marker_columns_in_either_view() {
    let own = msg(
        false,
        "own",
        "A direct answer that wraps at this width.",
        DemiMeta::default(),
    );
    let thought = TranscriptEntry {
        at: Timestamp(1),
        update: SessionUpdate::AgentThoughtChunk(ContentChunk::new(ContentBlock::Text(
            TextContent::new("no rail"),
        ))),
    };
    let entries = [
        own,
        source("child", "A verified child source that wraps at this width."),
        reply(
            "response",
            "child",
            "An attributed direct answer that wraps at this width.",
        ),
        msg(
            true,
            "unknown",
            &result_text("Unverified child-looking mail"),
            DemiMeta::default(),
        ),
        tool("read", "generic output", false),
        thought,
    ];
    let mut v = TranscriptView::from_entries(&entries);
    for all in [false, true] {
        general(&mut v, "Parent", "Atlas", all);
        for seen in [false, true] {
            // Include old state for an input with no typed result origin.
            v.set_chat_blocks(HashMap::from([(0, seen), (1, seen), (2, seen), (3, seen)]));
            let lines = v.snapshot_lines(29);
            let text = plain(&lines).join("\n");
            let marker = if seen { "Read" } else { "Unread" };
            assert!(text.contains(&format!("│ {marker} · Parent\n")), "{text}");
            assert!(
                text.contains(&format!("│ {marker} · Parent · re Atlas")),
                "{text}"
            );
            for (id, fg) in [
                (0, Color::Indexed(248)),
                (1, Color::Rgb(86, 148, 159)),
                (2, Color::Indexed(248)),
            ] {
                let rows = extent(&v, id);
                assert_eq!(rows.len() == 1, seen);
                assert!(
                    lines[rows].iter().all(
                        |row| row.spans[0].content == "│ " && row.spans[0].style.fg == Some(fg)
                    )
                );
            }
            for id in if all { 3..6 } else { 3..4 } {
                assert!(
                    lines[extent(&v, id)]
                        .iter()
                        .all(|row| !row.to_string().starts_with("│"))
                );
            }
            assert_eq!(
                v.chat_indicators().collect::<Vec<_>>(),
                (0..3)
                    .map(|id| (id, extent(&v, id).start, 2..2 + marker.len()))
                    .collect::<Vec<_>>()
            );
        }
        v.set_chat_blocks(HashMap::from([(0, false)]));
        v.snapshot_lines(7); // Unread cannot fit after the gutter.
        assert_eq!(v.chat_indicators().count(), 0);
    }
}

#[test]
fn typed_and_older_prompts_ignore_stale_fold_data_in_either_view() {
    let director = msg(
        true,
        "director-input",
        "Director-authored input.",
        DemiMeta {
            origin: Some(Origin::Director),
            ..Default::default()
        },
    );
    let human = msg(
        true,
        "human-input",
        "Human-authored input.",
        DemiMeta {
            origin: Some(Origin::Human),
            ..Default::default()
        },
    );
    let untyped = msg(
        true,
        "unknown-input",
        "Unattributed input.",
        DemiMeta::default(),
    );
    let parent = msg(
        true,
        "worker-dispatch",
        &result_text("Literal task content"),
        DemiMeta {
            origin: Some(Origin::Agent),
            ..Default::default()
        },
    );
    // A capped page may start with a verified result. It remains eligible;
    // actual prompts later on the page cannot inherit a read state.
    let mut v = TranscriptView::from_entries(&[
        source("verified", "Real child reply"),
        director,
        human,
        untyped,
        parent,
    ]);
    v.set_chat_blocks(HashMap::from([
        (0, false),
        (1, true),
        (2, true),
        (3, true),
        (4, true),
    ]));
    for all in [false, true] {
        general(&mut v, "Worker", "Child", all);
        let text = plain(&v.snapshot_lines(60)).join("\n");
        assert!(
            text.contains("\n\nDirector\nDirector-authored input."),
            "{text}"
        );
        let human = extent(&v, 2);
        assert_eq!(human.len(), 1);
        let row = &v.lines(human.start, 1)[0];
        assert_eq!(row.to_string(), "Human-authored input.");
        assert_eq!(row.style, theme::OWNER);
        assert_eq!(
            crate::selection::selected_text(
                &v.visible_copy_rows(100).cloned().collect::<Vec<_>>(),
                (human.start, 0),
                (human.start, 60)
            ),
            "Human-authored input."
        );
        assert!(text.contains("Unattributed input."), "{text}");
        assert!(
            text.contains("\nLiteral task content\n</agent-result>"),
            "{text}"
        );
        assert_eq!(text.matches("Unread").count(), 1, "{text}");
        assert!(!text.contains("Read"), "{text}");
        assert!(v.chat_block_is_selectable(0));
        assert!((1..5).all(|id| !v.chat_block_is_selectable(id)));
        assert_eq!(
            v.chat_indicators().collect::<Vec<_>>(),
            [(0, extent(&v, 0).start, 2..8)]
        );
    }
}

#[test]
fn correspondence_requires_agent_origin_and_one_intact_envelope_in_both_views() {
    use demi_protocol::envelope::format_agent_message;

    let body = "Progress **report**.\n\n`</agent-message>` stays in the body.";
    let envelope = format_agent_message("review & co\u{202e}", &AgentId::from("A1"), body);
    let nested = format_agent_message("False sender", &AgentId::from("A2"), "Nested content");
    let nested_envelope = format_agent_message("Parent", &AgentId::from("parent"), &nested);
    let inputs = [
        (Some(Origin::Agent), envelope.clone()),
        (Some(Origin::Director), nested_envelope),
        (Some(Origin::Human), envelope.clone()),
        (None, envelope.clone()),
        // The ID records that this origin is from an incomplete replay.
        (Some(Origin::Agent), envelope.clone()),
        (Some(Origin::Agent), format!("{envelope}\n\nOther input")),
        (
            Some(Origin::Director),
            envelope.trim_end_matches("</agent-message>").into(),
        ),
    ];
    let entries = inputs
        .iter()
        .enumerate()
        .map(|(id, (origin, text))| {
            msg(
                true,
                &if id == 4 {
                    "gap:input-4".into()
                } else {
                    format!("input-{id}")
                },
                text,
                DemiMeta {
                    origin: *origin,
                    ..Default::default()
                },
            )
        })
        .collect::<Vec<_>>();
    // Same normalized format saved/loaded across presentations; no live sender lookup.
    let saved = serde_json::to_string(&entries).unwrap();
    let entries: Vec<TranscriptEntry> = serde_json::from_str(&saved).unwrap();
    let mut v = TranscriptView::from_entries(&entries);
    v.set_chat_blocks((0..entries.len() as ItemId).map(|id| (id, true)).collect());
    for all in [false, true] {
        general(&mut v, "Worker", "Child", all);
        let lines = v.snapshot_lines(100);
        let mail = extent(&v, 0);
        assert_eq!(lines[mail.start].to_string(), "review & co� · message");
        assert_ne!(lines[mail.start + 1].style, theme::OWNER);
        assert!(
            v.visible_copy_rows(100)
                .nth(mail.start)
                .unwrap()
                .cells
                .is_empty()
        );
        assert_eq!(
            crate::selection::selected_text(
                &v.visible_copy_rows(100).cloned().collect::<Vec<_>>(),
                (mail.start, 0),
                (mail.end - 1, 100)
            ),
            "Progress report.\n\n</agent-message> stays in the body."
        );
        let nested = plain(&lines[extent(&v, 1)]).join("\n");
        assert!(
            nested.contains("Parent · message")
                && nested.contains("<agent-message from=\"False sender\""),
            "{nested}"
        );
        for (i, (_, input)) in inputs.iter().enumerate().skip(2) {
            let range = extent(&v, i as ItemId);
            let rows = plain(
                &lines[range.start + usize::from(inputs[i].0 == Some(Origin::Director))..range.end],
            )
            .join("\n");
            // Preserve the actual source, including Markdown markers and the guarded end tag.
            assert_eq!(rows, input.trim_end_matches('\n'));
        }
        assert_eq!(v.chat_indicators().count(), 0);
        assert!((0..entries.len() as ItemId).all(|id| !v.chat_block_is_selectable(id)));
    }
}

#[test]
fn all_wait_has_separate_tool_chrome_body_and_receipt_hit() {
    let detail = "First line.\n\nExpanded wait detail.";
    let wait = tool("wait", &result_text(detail), true);
    let mut v = TranscriptView::from_entries(&[wait]);
    general(&mut v, "Parent", "Atlas", true);
    v.set_chat_blocks(HashMap::from([(0, None)]));
    let rows = v.snapshot_lines(80);
    assert!(rows[0].to_string().starts_with("  wait ✓"));
    assert_eq!(rows[1].to_string(), "│ Unread · Atlas · wait result");
    assert_eq!(v.chat_indicators().collect::<Vec<_>>(), [(0, 1, 2..8)]);
    assert!(v.visible_copy_rows(10).nth(1).unwrap().cells.is_empty());
    assert!(!plain(&rows).join("\n").contains("Expanded wait detail."));

    v.scroll = 1; // Chrome is above the viewport; the badge is not.
    v.focus_step(true, 1);
    assert_eq!(v.focused, Some(0));
    assert_eq!(v.scroll, 1);
    v.scroll = 0;
    assert!(v.click(1)); // Result selection isn't tool expansion.
    assert!(v.expanded.is_empty());
    assert!(v.click(0)); // Chrome expands locally without a receipt.
    assert!(v.expanded.contains(&0));
    assert!(
        plain(&v.snapshot_lines(80))
            .join("\n")
            .contains(detail.replace("\n", "\n│ ").as_str())
    );
    v.set_chat_blocks(HashMap::from([(0, true)]));
    let rows = v.snapshot_lines(80);
    assert_eq!(rows.len(), 2);
    assert!(rows[0].to_string().starts_with("  wait ✓"));
    assert_eq!(v.chat_indicators().collect::<Vec<_>>(), [(0, 1, 2..6)]);
    assert!(v.click(0)); // Still selectable, but do not secretly toggle hidden raw output.
    assert!(v.expanded.contains(&0));
    v.set_chat_blocks(HashMap::from([(0, false)]));
    assert!(v.snapshot_lines(80).len() > 2);
    assert!(v.click(0));
    assert_eq!(v.snapshot_lines(80).len(), 3);
    v.prepare(7);
    assert_eq!(v.chat_indicators().count(), 0);
}

#[test]
fn normalized_reply_receipts_preserve_source_and_response_attribution() {
    let entries = [
        source("u", "settled source"),
        reply("a", "u", "full response\nsecond paragraph"),
    ];
    let mut v = TranscriptView::from_entries(&entries);
    general(&mut v, "Demi", "Atlas", false);
    v.set_chat_blocks(HashMap::from([(0, None), (1, Some(true))]));
    let folded = plain(&v.snapshot_lines(60)).join("\n");
    assert!(folded.contains("Unread · Atlas"), "{folded}");
    assert!(folded.contains("Read · Demi · re Atlas"), "{folded}");
    assert!(
        !folded.contains("full response") && !folded.contains("second paragraph"),
        "{folded}"
    );

    v.set_chat_blocks(HashMap::from([(0, None), (1, Some(false))]));
    let open = plain(&v.snapshot_lines(60)).join("\n");
    assert!(open.contains("Unread · Demi · re Atlas"), "{open}");
    assert!(
        open.contains("full response") && open.contains("second paragraph"),
        "{open}"
    );
}

#[test]
fn indexed_reply_fallbacks_append_in_quiet_keep_ids_and_never_prove_body_visibility() {
    let first = source("u1", "first paragraph\n\nsecond paragraph");
    let later = source("u2", "later source");
    let fallback_id = (1_u64 << 63) | 7;
    let fallback = |text: &str| Item {
        id: fallback_id,
        rev: 0,
        body: ItemBody::IndexedExcerpt {
            label: "Atlas · turn 7".into(),
            reason: "Rich reply unavailable · indexed excerpt".into(),
            text: text.into(),
        },
    };
    let mut v = TranscriptView::from_entries(std::slice::from_ref(&first));
    let excerpt = "exact fallback line one\nexact fallback line two";
    v.set_indexed_chat_blocks(vec![fallback(excerpt)]);
    v.set_chat_blocks(HashMap::from([(0, None), (fallback_id, Some(false))]));
    general(&mut v, "Parent", "Atlas", false);
    let drawn = plain(&v.snapshot_lines(80)).join("\n");
    assert!(drawn.contains("Unread · Atlas"), "{drawn}");
    assert!(drawn.contains("Unread · Atlas · turn 7"), "{drawn}");
    assert!(
        drawn.contains("Rich reply unavailable · indexed excerpt"),
        "{drawn}"
    );
    assert!(drawn.contains("exact fallback line two"), "{drawn}");
    v.set_indexed_chat_blocks(vec![fallback(excerpt)]);
    assert_eq!(
        v.layout_width(),
        Some(80),
        "unchanged refresh keeps painted hit geometry"
    );
    v.set_indexed_chat_blocks(vec![fallback("Corrected fallback")]);
    assert_eq!(v.layout_width(), None, "changed content invalidates paint");
    assert_eq!(plain(&v.visible(usize::MAX)).join("\n"), drawn);
    assert!(
        plain(&v.snapshot_lines(80))
            .join("\n")
            .contains("Corrected fallback")
    );
    assert_eq!(
        v.items.len(),
        1,
        "fallback is not normalized transcript state"
    );
    assert_eq!(v.items[0].id, 0);
    assert!(v.chat_block_is_selectable(fallback_id));
    assert!(v.item_start(fallback_id).is_some());
    assert!(
        v.fully_visible_items(usize::MAX)
            .any(|(id, _)| id == fallback_id)
    );
    assert!(
        !v.fully_visible_bodies(usize::MAX)
            .any(|(id, _)| id == fallback_id)
    );

    let (source_id, body) = v
        .fully_visible_bodies(usize::MAX)
        .find(|(id, _)| *id == 0)
        .unwrap();
    assert_eq!(source_id, 0);
    assert!(body.rows.start > 0, "receipt heading is not body evidence");
    assert_eq!(body.gutter, Some(&(0..2)));
    let body_len = body.rows.len();
    v.scroll = v.item_start(0).unwrap() + body.rows.start;
    let (_, visible_body) = v
        .fully_visible_bodies(body_len)
        .find(|(id, _)| *id == 0)
        .unwrap();
    assert_eq!(visible_body.rows, 0..body_len);
    assert_eq!(visible_body.gutter, Some(&(0..2)));
    assert_eq!(
        visible_body.source_text(),
        "first paragraph\n\nsecond paragraph"
    );
    let visible = plain(&v.visible(body_len)).join("\n");
    assert!(visible.contains("first paragraph") && visible.contains("second paragraph"));
    assert!(!visible.contains("Unread"));
    assert_eq!(v.fully_visible_bodies(body_len - 1).count(), 0);

    // The candidate list is independent from positional entries.
    v.sync_entries(&[first, later], &HashSet::new());
    assert_eq!(
        v.items.iter().map(|item| item.id).collect::<Vec<_>>(),
        [0, 1]
    );
    v.prepare(80);
    assert!(v.item_start(fallback_id).is_some());

    v.general_scope(Some((
        &lane().root_id,
        "Parent",
        [(lane().lead_id, "Atlas".to_owned())].into(),
        true,
    )));
    let raw = plain(&v.snapshot_lines(80)).join("\n");
    assert!(!raw.contains("Atlas · turn 7"), "{raw}");
    assert_eq!(v.item_start(fallback_id), None);
}

#[test]
fn scroll_anchors_round_trip_stable_item_ids_and_signed_offsets() {
    let anchor = ScrollAnchor::from_parts((1_u64 << 63) | 3, -2);
    assert_eq!(anchor.parts(), ((1_u64 << 63) | 3, -2));
}
