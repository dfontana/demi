use super::*;
use crate::tests::plain_lines as plain;
use demi_protocol::acp::{
    ContentBlock, ContentChunk, MessageId, SessionUpdate, TextContent, ToolCall, ToolCallContent,
    ToolCallStatus,
};
use demi_protocol::chat::{ChatBlockKind, HistoricalTopicBlock};
use demi_protocol::ids::Timestamp;
use demi_protocol::meta::{
    CoordinationNotice, CoordinationNoticeKind, DemiMeta, ExtraToolKind, Origin,
    ProjectReplyContext, ProjectResultProvenance,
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
fn only_verified_outcomes_are_hidden_in_quiet_chat() {
    use demi_protocol::agent::ReportOutcome;
    let original = "Outcome: chat\nA normal answer.";
    let mut v = view(vec![ItemBody::Assistant(original.into())]);
    general(&mut v, "Demi", "Atlas", false);
    let screen = |v: &mut TranscriptView| plain(&v.snapshot_lines(64)).join("\n");
    assert!(screen(&mut v).contains("Outcome: chat"));
    v.set_report_outcomes([(0, ReportOutcome::Complete)].into());
    assert!(screen(&mut v).contains("Outcome: chat"));
    v.set_report_outcomes([(0, ReportOutcome::Chat)].into());
    let quiet = screen(&mut v);
    assert!(quiet.contains("A normal answer.") && !quiet.contains("Outcome: chat"));
    assert!(matches!(&v.items[0].body, ItemBody::Assistant(md) if md == original));
    general(&mut v, "Demi", "Atlas", true);
    assert!(screen(&mut v).contains("Outcome: chat"));
}

#[test]
fn verified_header_in_its_own_text_block_does_not_run_into_the_chat_body() {
    use demi_protocol::agent::ReportOutcome;
    // The adapter verifies the joined settlement, while transcript deltas
    // have no implicit newline across the text block boundary.
    let rendered = "Outcome: blockedWaiting for approval.";
    assert_eq!(ReportOutcome::parse(rendered).0, ReportOutcome::Missing);
    let mut v = view(vec![ItemBody::Assistant(rendered.into())]);
    general(&mut v, "Demi", "Atlas", false);
    v.set_report_outcomes([(0, ReportOutcome::Blocked)].into());
    let quiet = plain(&v.snapshot_lines(64)).join("\n");
    assert!(quiet.contains("Waiting for approval.") && !quiet.contains("Outcome:"));
    general(&mut v, "Demi", "Atlas", true);
    assert!(plain(&v.snapshot_lines(64)).join("\n").contains(rendered));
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
    assert_eq!(v.scroll, 7);
    v.focus_step(false, 3);
    assert_eq!(v.scroll, 5);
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
fn empty_assistant_markdown_has_no_native_or_general_geometry() {
    let thought = |text: &str| TranscriptEntry {
        at: Timestamp(1),
        update: SessionUpdate::AgentThoughtChunk(ContentChunk::new(ContentBlock::Text(
            TextContent::new(text),
        ))),
    };
    let entries = [
        thought("before thought"),
        msg(false, "empty", "", DemiMeta::default()),
        msg(false, "whitespace", " \n\t ", DemiMeta::default()),
        msg(
            false,
            "definition",
            "[unused]: https://example.test",
            DemiMeta::default(),
        ),
        thought("after thought"),
    ];
    let mut view = TranscriptView::from_entries(&entries);
    view.set_chat_blocks(HashMap::from([
        (1, Some(false)),
        (2, Some(false)),
        (3, Some(false)),
    ]));
    let empty_ids = [1, 2, 3];

    // Native view: the blank Markdown entries cannot split two block rows.
    assert_eq!(
        plain(&view.snapshot_lines(80)),
        ["  before thought", "  after thought"]
    );
    for id in empty_ids {
        assert_eq!(view.item_start(id), None);
        assert_eq!(view.chat_heading_row(id), None);
        assert!(view.fully_visible_items(80).all(|(placed, _)| placed != id));
    }
    assert_eq!(view.hit(0), Some(Hit::Tool(0)));
    assert_eq!(view.hit(1), Some(Hit::Tool(4)));
    assert!(view.fold_indicators().next().is_none());
    let copy: Vec<_> = view.visible_copy_rows(80).cloned().collect();
    assert_eq!(
        copy.iter().map(|row| row.text.as_str()).collect::<Vec<_>>(),
        ["before thought", "after thought"]
    );
    assert_eq!(
        crate::selection::selected_text(&copy, (0, 0), (1, 80)),
        "before thought\nafter thought"
    );

    // Quiet hides thoughts; All retains both thoughts, with no spacer or fake
    // ▾ Assistant heading contributed by the empty, mapped Markdown entries.
    general(&mut view, "Demi", "Atlas", false);
    assert!(view.snapshot_lines(80).is_empty());
    assert!(view.visible_copy_rows(80).next().is_none());
    assert_eq!(view.hit(0), None);
    for id in empty_ids {
        assert_eq!(view.item_start(id), None);
        assert_eq!(view.chat_heading_row(id), None);
        assert!(view.fully_visible_items(80).all(|(placed, _)| placed != id));
    }
    general(&mut view, "Demi", "Atlas", true);
    assert_eq!(
        plain(&view.snapshot_lines(80)),
        ["  before thought", "  after thought"]
    );
    assert_eq!(view.hit(0), Some(Hit::Tool(0)));
    assert_eq!(view.hit(1), Some(Hit::Tool(4)));
    assert!(view.fold_indicators().next().is_none());
}

#[test]
fn streaming_empty_assistant_becomes_visible_in_quiet_and_all() {
    for all in [false, true] {
        let mut entries = [msg(false, "stream", " \n ", DemiMeta::default())];
        let mut view = TranscriptView::from_entries(&entries);
        general(&mut view, "Demi", "Atlas", all);

        assert!(view.snapshot_lines(80).is_empty());
        assert_eq!(view.item_start(0), None);
        assert_eq!(view.chat_heading_row(0), None);
        assert!(view.visible_copy_rows(80).next().is_none());
        assert_eq!(view.hit(0), None);
        assert!(!view.click(0));
        assert!(view.fold_indicators().next().is_none());

        entries[0] = msg(
            false,
            "stream",
            "Streamed answer.\n\n---",
            DemiMeta::default(),
        );
        view.sync_entries(&entries, &HashSet::from([0]));
        assert_eq!(
            plain(&view.snapshot_lines(80)),
            ["│ Demi", "│ Streamed answer.", "│ ", "│ ---"]
        );
        assert_eq!(view.item_start(0), Some(0));
        assert_eq!(view.chat_heading_row(0), None);
        assert!(view.fold_indicators().next().is_none());
        assert_eq!(view.hit(0), Some(Hit::Item(0)));
        assert!(!view.click(0), "unmapped projected prose is not foldable");
    }
}

#[test]
fn explicit_fold_keeps_its_real_assistant_heading_in_quiet_and_all() {
    let mut view = TranscriptView::from_entries(&[msg(
        false,
        "folded",
        "Visible first line.\n\nImportant second paragraph.",
        DemiMeta::default(),
    )]);
    view.set_chat_blocks(HashMap::from([(0, Some(true))]));
    for all in [false, true] {
        general(&mut view, "Demi", "Atlas", all);
        assert_eq!(plain(&view.snapshot_lines(80)), ["│ ▸ Demi"]);
        assert_eq!(view.item_start(0), Some(0));
        assert_eq!(view.chat_heading_row(0), Some(0));
        assert_eq!(view.fold_indicators().collect::<Vec<_>>(), [(0, 0, 2..3)]);
        assert_eq!(view.hit(0), Some(Hit::Item(0)));
        assert!(!view.fully_visible_bodies(80).any(|(id, _)| id == 0));
    }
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

fn grouped_tool(id: &str, name: &str, output: &str, role: CodemodeRole) -> TranscriptEntry {
    let mut entry = tool_with_id(id, name, output, false);
    let SessionUpdate::ToolCall(t) = &mut entry.update else {
        panic!()
    };
    DemiMeta {
        codemode: Some(role),
        ..Default::default()
    }
    .write(&mut t.meta);
    entry
}

#[test]
fn codemode_needs_an_unbroken_chain_from_the_exact_parent() {
    use demi_protocol::meta::{
        CodemodeCall,
        CodemodeRole::{Child, Parent},
    };

    let a = CodemodeCall {
        launch: 1,
        execution: 1,
    };
    let b = CodemodeCall {
        launch: 1,
        execution: 2,
    };
    let other_launch = CodemodeCall {
        launch: 2,
        execution: 1,
    };
    let parent = grouped_tool("p", "codemode", "first", Parent(a));
    let child = grouped_tool("x", "read", "child", Child(a));
    let mut entries = vec![parent.clone(), child.clone()];
    let mut v = TranscriptView::from_entries(&entries[1..]);
    assert_eq!(plain(&v.snapshot_lines(40)), ["  read ✓ child"]);
    v.reset_entries(&entries);
    assert_eq!(plain(&v.snapshot_lines(40))[1], "  └─ read ✓ child");
    entries.push(grouped_tool("y", "read", "sibling", Child(a)));
    v.sync_entries(&entries, &HashSet::new());
    assert_eq!(
        plain(&v.snapshot_lines(40)),
        [
            "  codemode ✓ first",
            "  ├─ read ✓ child",
            "  └─ read ✓ sibling",
        ]
    );
    // Metadata alone changing must invalidate both this and adjacent rows.
    entries[1] = grouped_tool("x", "read", "child", Child(other_launch));
    v.sync_entries(&entries, &HashSet::from([1]));
    assert_eq!(
        plain(&v.snapshot_lines(40)),
        ["  codemode ✓ first", "  read ✓ child", "  read ✓ sibling",]
    );
    for intervening in [
        grouped_tool("other", "codemode", "second", Parent(b)),
        tool_with_id("p/1", "read", "ordinary", false),
        tool_with_id("other", "codemode", "unwitnessed", false),
    ] {
        v.reset_entries(&[parent.clone(), intervening, child.clone()]);
        let lines = plain(&v.snapshot_lines(40));
        assert_eq!(lines[0], "  codemode ✓ first");
        assert_eq!(lines[2], "  read ✓ child");
        assert!(!lines.join("").contains(['├', '└', '│']));
    }
}

#[test]
fn codemode_child_status_survives_a_long_name_on_a_phone() {
    use demi_protocol::meta::CodemodeCall;
    let call = CodemodeCall {
        launch: 1,
        execution: 1,
    };
    let name = "synthetic_long_tool_for_regression";
    let mut child = grouped_tool("long", name, "problem", CodemodeRole::Child(call));
    let SessionUpdate::ToolCall(t) = &mut child.update else {
        panic!()
    };
    t.status = ToolCallStatus::Failed;
    let mut v = TranscriptView::from_entries(&[
        grouped_tool("p", "codemode", "script", CodemodeRole::Parent(call)),
        child,
    ]);
    // The 40-column terminal has a 38-column transcript.
    let compact = v.snapshot_lines(38);
    assert!(compact[1].to_string().ends_with("… ✗"), "{compact:?}");
    assert!(compact[1].width() <= 38);
    assert!(
        v.snapshot_lines(54)[1]
            .to_string()
            .contains(&format!("{name} ✗"))
    );
}

#[test]
fn codemode_gutter_is_not_source_text_and_keeps_wrapped_targets_and_hits() {
    use demi_protocol::meta::{
        CodemodeCall,
        CodemodeRole::{Child, Parent},
    };
    let call = CodemodeCall {
        launch: 1,
        execution: 1,
    };
    let mut link = grouped_tool(
        "child",
        "web_fetch",
        "[Details](https://example.org/long-document)",
        Child(call),
    );
    let SessionUpdate::ToolCall(t) = &mut link.update else {
        panic!()
    };
    t.kind = demi_protocol::acp::ToolKind::Fetch;
    let entries = [
        grouped_tool("p", "codemode", "first\nsecond", Parent(call)),
        link,
        grouped_tool("last", "read", "last", Child(call)),
    ];
    let mut v = TranscriptView::from_entries(&entries);
    v.expanded.extend([0, 1]);
    for width in [40, 54, 120] {
        v.scroll = 0;
        let lines = v.snapshot_lines(width);
        assert!(lines.iter().all(|line| line.width() <= width));
        let ink = plain(&lines);
        assert_eq!(&ink[1..3], ["  │ first", "  │ second"]);
        let body = 4..v.item_start(2).unwrap();
        assert!(ink[body.clone()].iter().all(|s| s.starts_with("  │    ")));
        let link = &v.visible_web_links(40).nth(body.start).unwrap()[0];
        assert_eq!(link.target(), "https://example.org/long-document");
        assert_eq!(
            &ink[body.start]
                .chars()
                .skip(link.columns.start)
                .take(link.columns.len())
                .collect::<String>(),
            "Details"
        );
        let copy = v.visible_copy_rows(40).cloned().collect::<Vec<_>>();
        assert!(copy.iter().all(|row| !row.text.contains(['│', '├', '└'])));
        assert!(!copy[3].contains(2) && copy[3].contains(5));
        let text = crate::selection::selected_text(&copy, (body.start, 0), (body.end - 1, width));
        assert_eq!(text, "Details (https://example.org/long-document)");
        v.scroll = body.start;
        assert_eq!(v.hit(0), Some(Hit::Tool(1)));
        let anchor = v.scroll_anchor().unwrap();
        v.scroll = 0;
        v.restore_anchor(anchor);
        assert_eq!(v.visible(1)[0], lines[body.start]);
        assert!(v.focus_step(true, 4));
        assert_eq!(v.focused, Some(2));
        v.focused = None;
    }
    for width in 1..12 {
        assert!(
            v.snapshot_lines(width)
                .iter()
                .all(|line| line.width() <= width)
        );
    }
    general(&mut v, "Owner", "Worker", false);
    assert!(v.snapshot_lines(40).is_empty());
}

fn general(v: &mut TranscriptView, director: &str, lead: &str, raw: bool) {
    let ProjectResultProvenance { root_id, lead_id } = lane();
    v.set_coordination_labels([(lead_id.clone(), lead.to_owned())].into());
    v.general_scope(Some((
        &root_id,
        director,
        [(lead_id, lead.to_owned())].into(),
        raw,
    )));
}

fn topic_block(kind: ChatBlockKind, message: &str) -> HistoricalTopicBlock {
    let ProjectResultProvenance { root_id, lead_id } = lane();
    HistoricalTopicBlock {
        key: ChatBlockKey::from_transcript(kind, message.into()).unwrap(),
        director_id: root_id,
        lead_id: Some(lead_id),
        operation_id: "operation".into(),
    }
}

fn director_topic_block(kind: ChatBlockKind, message: &str) -> HistoricalTopicBlock {
    let mut claim = topic_block(kind, message);
    claim.lead_id = None;
    claim
}

#[test]
fn director_quiet_links_verified_leads_and_omits_historical_topics_without_reads() {
    let opening = topic_block(ChatBlockKind::User, "opening");
    let answer = topic_block(ChatBlockKind::Assistant, "answer");
    let human = DemiMeta {
        origin: Some(Origin::Human),
        ..Default::default()
    };
    let entries = [
        msg(true, "prompt", "Release at noon?", human.clone()),
        tool("wait", &result_text("Verified check passed"), true),
        reply("decision", "tool-wait", "Wait for the owner's decision."),
        source("relay", "Verified relay passed"),
        reply("risk", "relay", "Risk: preserve the old format."),
        msg(true, "opening", "Check both headers?", human),
        msg(false, "answer", "Keep both headers.", DemiMeta::default()),
        msg(
            false,
            "same-text",
            "Keep both headers.",
            DemiMeta::default(),
        ),
        tool_with_id("uncertain", "wait", "Unclassified wait detail", false),
    ];
    let mut v = TranscriptView::from_entries(&entries);
    v.set_director_conversation(true);
    v.set_historical_topic_blocks(
        &[
            (opening.key.clone(), opening.clone()),
            (answer.key.clone(), answer),
        ]
        .into(),
    );
    v.set_chat_blocks([(1, Some(false)), (3, Some(false)), (6, Some(true))].into());
    general(&mut v, "Demi", "Atlas", false);
    for width in [38, 52, 78, 118] {
        let quiet = plain(&v.snapshot_lines(width)).join("\n");
        assert!(!quiet.contains("Topic"));
        assert_eq!(quiet.matches("Enter Lead · Atlas").count(), 2);
        assert!(!quiet.contains("Enter Updates"));
        assert_eq!(quiet.matches("Keep both headers.").count(), 1);
        assert!(
            quiet.contains("Release at noon?") && quiet.contains("Wait for the owner's decision.")
        );
        assert!(quiet.contains("Risk: preserve the old format."));
        assert!(quiet.contains("wait ✓")); // Unclassified wait remains inspectable.
        assert!(
            !quiet.contains("Verified check passed") && !quiet.contains("Verified relay passed")
        );
        assert!(!quiet.contains("Check both headers?") && !quiet.contains("▸ "));
        assert!(v.fold_indicators().next().is_none());
        assert!(
            v.fully_visible_bodies(usize::MAX)
                .all(|(id, _)| ![1, 3, 5, 6].contains(&id))
        );
        assert!([5, 6].into_iter().all(|id| v.general_link(id).is_none()));
    }
    general(&mut v, "Demi", "Atlas", true);
    v.expanded.extend([1, 3, 8]);
    let all = plain(&v.snapshot_lines(78)).join("\n");
    assert!(!all.contains("Enter Topic") && !all.contains("Enter Lead"));
    assert!(all.contains("▸ Demi") && v.chat_heading_row(6).is_some());
    assert!(v.general_link(5).is_none());
    let mut tail = all.as_str();
    for body in [
        "Release at noon?",
        "Verified check passed",
        "Wait for the owner's decision.",
        "Verified relay passed",
        "Risk: preserve the old format.",
        "Check both headers?",
        "Keep both headers.",
        "Unclassified wait detail",
    ] {
        tail = tail
            .split_once(body)
            .unwrap_or_else(|| panic!("missing in order: {body}\n{all}"))
            .1;
    }
    assert_eq!(all.matches("Keep both headers.").count(), 1); // The saved fold remains intact.
}

#[test]
fn director_origin_compacts_the_exact_typed_pair_without_requiring_a_lead() {
    // The same transcript ID in two domains isn't a duplicate. Identical
    // visible text under a different ID isn't evidence of a second reply.
    let opening = director_topic_block(ChatBlockKind::User, "shared-id");
    let answer = director_topic_block(ChatBlockKind::Assistant, "shared-id");
    let unrelated = director_topic_block(ChatBlockKind::Assistant, "project-reply");
    let entries = [
        msg(
            true,
            "shared-id",
            "Check the CSV headers?",
            DemiMeta {
                origin: Some(Origin::Human),
                ..Default::default()
            },
        ),
        msg(
            false,
            "shared-id",
            "Keep both headers.",
            DemiMeta::default(),
        ),
        msg(
            false,
            "different",
            "Keep both headers.",
            DemiMeta::default(),
        ),
        reply("project-reply", "older-source", "Independent reply."),
    ];
    let mut v = TranscriptView::from_entries(&entries);
    v.set_director_conversation(true);
    general(&mut v, "Demi", "Atlas", false);
    v.set_historical_topic_blocks(
        &[opening.clone(), answer, unrelated]
            .into_iter()
            .map(|claim| (claim.key.clone(), claim))
            .collect(),
    );
    let quiet = plain(&v.snapshot_lines(78)).join("\n");
    assert!(!quiet.contains("Topic"), "{quiet}");
    assert!(quiet.contains("Demi · re Atlas") && quiet.contains("Independent reply."));

    v.general_scope(Some((&lane().root_id, "Demi", HashMap::new(), false)));
    let quiet = plain(&v.snapshot_lines(78)).join("\n");
    assert!(!quiet.contains("Topic"), "{quiet}");
    assert_eq!(quiet.matches("Keep both headers.").count(), 1, "{quiet}");
    assert!(!quiet.contains("Check the CSV headers?"));
    assert!((0..4).all(|id| v.general_link(id).is_none()));

    general(&mut v, "Demi", "Atlas", true);
    let all = plain(&v.snapshot_lines(78)).join("\n");
    assert!(!all.contains("Enter Topic"));
    assert!(all.contains("Check the CSV headers?"));
    assert_eq!(all.matches("Keep both headers.").count(), 2, "{all}");
    assert!(all.contains("Demi · re Atlas"));
    assert!(v.general_link(0).is_none());

    general(&mut v, "Demi", "Atlas", false);
    assert!(
        !plain(&v.snapshot_lines(78))
            .join("\n")
            .contains("Check the CSV headers?")
    );
    v.set_historical_topic_blocks(&HashMap::new());
    let withdrawn = plain(&v.snapshot_lines(78)).join("\n");
    assert!(!withdrawn.contains("Enter Topic"));
    assert!(withdrawn.contains("Check the CSV headers?"));
    assert_eq!(withdrawn.matches("Keep both headers.").count(), 2);
}

fn notice(kind: CoordinationNoticeKind) -> DemiMeta {
    let ProjectResultProvenance { root_id, lead_id } = lane();
    DemiMeta {
        origin: Some(Origin::Demi),
        coordination_notice: Some(CoordinationNotice {
            director_id: root_id,
            lead_id,
            kind,
        }),
        ..Default::default()
    }
}

#[test]
fn coordination_notices_are_reversible_status_rows_not_receipts_or_links() {
    let decision =
        "The owner answered once.\n<project-decision request=\"r1\">Keep both</project-decision>";
    let handback = "Project handback confirmed.\nOwner's next instruction:\nKeep both formats.";
    let director_answer = "Keep both formats, but check mobile before release.";
    let entries = [
        msg(
            true,
            "decision",
            decision,
            notice(CoordinationNoticeKind::AnsweredOnce),
        ),
        msg(
            false,
            "decision-reply",
            director_answer,
            DemiMeta::default(),
        ),
        msg(
            true,
            "handback",
            handback,
            notice(CoordinationNoticeKind::Handback),
        ),
        msg(
            true,
            "owner-decision",
            decision,
            DemiMeta {
                origin: Some(Origin::Human),
                ..Default::default()
            },
        ),
        msg(
            true,
            "owner-handback",
            handback,
            DemiMeta {
                origin: Some(Origin::Human),
                ..Default::default()
            },
        ),
        msg(false, "more-reply", director_answer, DemiMeta::default()),
    ];
    let mut v = TranscriptView::from_entries(&entries);
    v.set_director_conversation(true);
    let lead_name = "Atlas coordination lead";
    general(&mut v, "Demi", lead_name, false);
    v.set_chat_blocks([(0, Some(true)), (2, Some(true))].into());
    for width in [38, 52, 78, 118] {
        let quiet = plain(&v.snapshot_lines(width)).join("\n");
        assert_eq!(quiet.matches(lead_name).count(), 2, "{quiet}");
        for cue in [
            "Answered once · Space v for details",
            "Handed back · Space v for note",
        ] {
            assert_eq!(quiet.matches(cue).count(), 1, "{quiet}");
        }
        assert_eq!(quiet.matches("<project-decision").count(), 1, "{quiet}");
        assert_eq!(
            quiet.matches("Owner's next instruction:").count(),
            1,
            "{quiet}"
        );
        assert_eq!(quiet.matches("check mobile").count(), 2, "{quiet}");
        assert!(!quiet.contains("▸ ") && !quiet.contains("Enter Lead"));
    }
    for id in [0, 2] {
        assert!(v.general_link(id).is_none() && !v.chat_block_is_selectable(id));
    }
    assert!(v.fold_indicators().next().is_none());
    assert!(v.child_source_keys(&lane().root_id).next().is_none());
    assert!(
        v.fully_visible_bodies(usize::MAX)
            .all(|(id, _)| ![0, 2].contains(&id))
    );

    general(&mut v, "Demi", lead_name, true);
    let all = plain(&v.snapshot_lines(118)).join("\n");
    assert!(!all.contains("Space v for"));
    assert_eq!(all.matches(decision).count(), 2, "{all}");
    assert_eq!(all.matches(handback).count(), 2, "{all}");
    assert_eq!(all.matches(director_answer).count(), 2, "{all}");
    general(&mut v, "Demi", lead_name, false);
    let quiet = plain(&v.snapshot_lines(118)).join("\n");
    assert_eq!(quiet.matches("Space v for").count(), 2);
    assert_eq!(quiet.matches(director_answer).count(), 2);
}

#[test]
fn coordination_notices_fail_open_outside_the_exact_unambiguous_quiet_user_source() {
    let kind = CoordinationNoticeKind::AnsweredOnce;
    let witnessed = notice(kind);
    let mut foreign = notice(kind);
    foreign.coordination_notice.as_mut().unwrap().director_id = "other".into();
    let mut missing_lead = notice(kind);
    missing_lead.coordination_notice.as_mut().unwrap().lead_id = "other".into();
    let mut conflicting = notice(kind);
    conflicting.project_result = Some(lane());
    let mut wrong_origin = notice(kind);
    wrong_origin.origin = Some(Origin::Human);
    let raw = "<project-decision>ordinary visible text</project-decision>";
    let entries = [
        msg(true, "dup", raw, witnessed.clone()),
        msg(true, "dup", raw, DemiMeta::default()),
        msg(true, "foreign", raw, foreign),
        msg(true, "other-lead", raw, missing_lead),
        msg(true, "two-kinds", raw, conflicting),
        msg(true, "wrong-origin", raw, wrong_origin),
        msg(
            true,
            "non-witness",
            raw,
            DemiMeta {
                origin: Some(Origin::Demi),
                ..Default::default()
            },
        ),
        msg(true, "gap:L1u1", raw, witnessed.clone()),
        msg(
            false,
            "answer",
            "Director's full answer.",
            witnessed.clone(),
        ),
    ];
    let mut v = TranscriptView::from_entries(&entries);
    v.set_director_conversation(true);
    general(&mut v, "Demi", "Atlas", false);
    let quiet = plain(&v.snapshot_lines(78)).join("\n");
    assert!(
        !quiet.contains("Space v for") && !quiet.contains("Enter Lead"),
        "{quiet}"
    );
    assert_eq!(quiet.matches(raw).count(), 8, "{quiet}");
    assert!(quiet.contains("Director's full answer."));

    v.reset_entries(&[msg(true, "verified", raw, witnessed)]);
    v.set_director_conversation(false);
    let worker = plain(&v.snapshot_lines(78)).join("\n");
    assert!(worker.contains(raw) && !worker.contains("Space v for"));
}

#[test]
fn director_quiet_fails_open_on_unverified_ambiguous_and_foreign_topic_keys() {
    use demi_protocol::{meta::TopicLink, project::ProjectScope};
    let reused = topic_block(ChatBlockKind::Assistant, "reused");
    let mut foreign = topic_block(ChatBlockKind::Assistant, "foreign");
    foreign.director_id = "someone-else".into();
    let mut conflicts = topic_block(ChatBlockKind::Assistant, "conflicts");
    conflicts.lead_id = Some("another-lead".into());
    let ProjectResultProvenance { root_id, lead_id } = lane();
    let human = DemiMeta {
        origin: Some(Origin::Human),
        topic_origin: Some(TopicLink {
            scope: ProjectScope {
                director_id: root_id,
                lead_id,
            },
            topic_id: "topic".into(),
            operation_id: "operation".into(),
        }),
        ..Default::default()
    };
    let entries = [
        msg(true, "claimed", "Ledger absent", human.clone()),
        msg(
            true,
            "conflicting-opening",
            "Conflicting opening",
            human.clone(),
        ),
        msg(false, "conflicts", "Conflicting reply", DemiMeta::default()),
        msg(false, "reused", "First use", DemiMeta::default()),
        msg(false, "reused", "Second use", DemiMeta::default()),
        msg(false, "foreign", "Wrong director", DemiMeta::default()),
        msg(true, "gap:old", "Partial log", human),
    ];
    let mut v = TranscriptView::from_entries(&entries);
    v.set_director_conversation(true);
    general(&mut v, "Demi", "Atlas", false);
    let mut opening = topic_block(ChatBlockKind::User, "conflicting-opening");
    opening.operation_id = "conflict".into();
    conflicts.operation_id = "conflict".into();
    foreign.operation_id = "foreign".into();
    v.set_historical_topic_blocks(
        &[opening, conflicts, reused, foreign]
            .into_iter()
            .map(|claim| (claim.key.clone(), claim))
            .collect(),
    );
    let text = plain(&v.snapshot_lines(52)).join("\n");
    assert!(!text.contains("Enter Topic"));
    for body in [
        "Ledger absent",
        "Conflicting opening",
        "Conflicting reply",
        "First use",
        "Second use",
        "Wrong director",
        "Partial log",
    ] {
        assert!(text.contains(body), "missing {body}");
    }
}

#[test]
fn director_origin_fails_open_on_foreign_mistyped_duplicate_and_conflicting_proof() {
    let human = DemiMeta {
        origin: Some(Origin::Human),
        ..Default::default()
    };
    let annotated = demi_protocol::meta::TopicLinkV2 {
        scope: demi_protocol::meta::TopicScopeV2 {
            director_id: lane().root_id,
            lead_id: None,
        },
        topic_id: "historical-topic".into(),
        operation_id: "annotation-only".into(),
    };
    let entries = [
        msg(false, "foreign", "Foreign director", DemiMeta::default()),
        msg(
            true,
            "annotation-only",
            "No current ledger witness",
            DemiMeta {
                topic_origin_v2: Some(annotated),
                ..human.clone()
            },
        ),
        msg(true, "mistyped", "Wrong witness kind", human.clone()),
        msg(true, "duplicate", "Original opening", human.clone()),
        msg(true, "duplicate", "Reused opening ID", DemiMeta::default()),
        msg(false, "paired", "Reply to duplicate", DemiMeta::default()),
        msg(true, "mixed-opening", "Director opening", human),
        msg(false, "mixed-answer", "Project reply", DemiMeta::default()),
        msg(
            false,
            "early-answer",
            "Out of order reply",
            DemiMeta::default(),
        ),
        msg(
            true,
            "late-opening",
            "Out of order opening",
            DemiMeta {
                origin: Some(Origin::Human),
                ..Default::default()
            },
        ),
    ];
    let mut foreign = director_topic_block(ChatBlockKind::Assistant, "foreign");
    foreign.director_id = "another-director".into();
    foreign.operation_id = "foreign-operation".into();
    let mut mistyped = director_topic_block(ChatBlockKind::Assistant, "mistyped");
    mistyped.operation_id = "mistyped-operation".into();
    let duplicate = director_topic_block(ChatBlockKind::User, "duplicate");
    let paired = director_topic_block(ChatBlockKind::Assistant, "paired");
    let mut mixed_opening = director_topic_block(ChatBlockKind::User, "mixed-opening");
    let mut mixed_answer = topic_block(ChatBlockKind::Assistant, "mixed-answer");
    mixed_opening.operation_id = "mixed-operation".into();
    mixed_answer.operation_id = mixed_opening.operation_id.clone();
    let mut early_answer = director_topic_block(ChatBlockKind::Assistant, "early-answer");
    let mut late_opening = director_topic_block(ChatBlockKind::User, "late-opening");
    early_answer.operation_id = "out-of-order".into();
    late_opening.operation_id = early_answer.operation_id.clone();
    let mut links: HashMap<_, _> = [
        foreign,
        duplicate,
        paired,
        mixed_opening,
        mixed_answer,
        early_answer,
        late_opening,
    ]
    .into_iter()
    .map(|claim| (claim.key.clone(), claim))
    .collect();
    // Even a hit under the right map key must match the witness key itself.
    links.insert(
        ChatBlockKey::from_transcript(ChatBlockKind::User, "mistyped".into()).unwrap(),
        mistyped,
    );
    let mut v = TranscriptView::from_entries(&entries);
    v.set_director_conversation(true);
    general(&mut v, "Demi", "Atlas", false);
    v.set_historical_topic_blocks(&links);
    let text = plain(&v.snapshot_lines(78)).join("\n");
    assert!(!text.contains("Enter Topic"), "{text}");
    for body in [
        "Foreign director",
        "No current ledger witness",
        "Wrong witness kind",
        "Original opening",
        "Reused opening ID",
        "Reply to duplicate",
        "Director opening",
        "Project reply",
        "Out of order reply",
        "Out of order opening",
    ] {
        assert!(text.contains(body), "missing {body}\n{text}");
    }
}

#[test]
fn verified_topic_reply_without_loaded_opening_tracks_withdrawn_proof_and_live_scope() {
    let answer = topic_block(ChatBlockKind::Assistant, "answer");
    let mut v = TranscriptView::from_entries(&[msg(
        false,
        "answer",
        "Settled topic text",
        DemiMeta::default(),
    )]);
    v.set_director_conversation(true);
    general(&mut v, "Demi", "Atlas", false);
    assert!(
        plain(&v.snapshot_lines(52))
            .join("\n")
            .contains("Settled topic text")
    );
    let links = [(answer.key.clone(), answer)].into();
    v.set_historical_topic_blocks(&links);
    let quiet = plain(&v.snapshot_lines(52)).join("\n");
    assert!(!quiet.contains("Settled topic text") && !quiet.contains("Topic"));
    v.set_historical_topic_blocks(&HashMap::new());
    assert!(
        plain(&v.snapshot_lines(52))
            .join("\n")
            .contains("Settled topic text")
    );
    v.set_historical_topic_blocks(&links);
    v.general_scope(Some((&lane().root_id, "Demi", HashMap::new(), false)));
    assert!(
        plain(&v.snapshot_lines(52))
            .join("\n")
            .contains("Settled topic text")
    );
    v.set_director_conversation(false);
    general(&mut v, "Worker", "Child", false);
    assert!(
        plain(&v.snapshot_lines(52))
            .join("\n")
            .contains("Settled topic text")
    );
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
    assert_eq!(rail(&v, 0), foam);
    assert_eq!(rail(&v, 1), love);
    assert_eq!(rail(&v, 2), foam);
    assert_eq!(rail(&v, 3), love);
    assert_eq!(rail(&v, 4), foam);
    assert_eq!(rail(&v, 5), love);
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
        assert!(rows.contains("▸ Child lead"), "{rows}");
        assert!(
            !rows.contains("Verified historical body.") && !rows.contains("▸ Old Name"),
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
            v.fold_indicators().map(|(id, _, _)| id).collect::<Vec<_>>(),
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
    assert_eq!(rail(&v, 4), Some(Color::Rgb(180, 99, 122)));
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
    let parent = rail(&v, 0);
    let child = rail(&v, 1);
    assert!(parent.is_some() && child.is_some() && parent != child);
    assert!(!rows[extent(&v, 0).start].to_string().contains(" · re "));
    assert_eq!(rail(&v, 2), parent);
    assert_eq!(rail(&v, 3), parent);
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
    assert_ne!(rail(&v, 1), child);
    assert_eq!(rail(&v, 2), parent);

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
    assert_eq!(rail(&v, 2), parent);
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
    assert_eq!(rail(&v, 1), Some(Color::Rgb(180, 99, 122)));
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
    assert_eq!(rail(&v, 1), Some(Color::Rgb(180, 99, 122)));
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
    assert!(folded.contains("▸ Assistant"), "{folded}");
    assert!(!folded.contains("important second paragraph"), "{folded}");
    assert!(folded.contains("▾ delegate"), "{folded}");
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
    assert!(opened.contains("▾ Assistant"), "{opened}");
    assert!(opened.contains("important second paragraph"), "{opened}");
    assert!(opened.contains("▸ delegate"), "{opened}");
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
    assert!(untouched.contains("▾ Atlas"), "{untouched}");
    assert!(untouched.contains("verified short body"), "{untouched}");

    v.set_chat_blocks(HashMap::from([(0, Some(false))]));
    let opened = plain(&v.snapshot_lines(80)).join("\n");
    assert!(opened.contains("▾ Atlas"), "{opened}");
    assert!(opened.contains("verified short body"), "{opened}");

    v.set_chat_blocks(HashMap::from([(0, Some(true))]));
    let folded = plain(&v.snapshot_lines(80)).join("\n");
    assert_eq!(folded, "  wait ✓ \n│ ▸ Atlas · wait result");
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
            let marker = if seen { "▸" } else { "▾" };
            assert!(text.contains(&format!("│ {marker} Parent\n")), "{text}");
            assert!(
                text.contains(&format!("│ {marker} Parent · re Atlas")),
                "{text}"
            );
            for (id, fg) in [
                (0, Color::Rgb(86, 148, 159)),
                (1, Color::Rgb(180, 99, 122)),
                (2, Color::Rgb(86, 148, 159)),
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
                v.fold_indicators().collect::<Vec<_>>(),
                (0..3)
                    .map(|id| (id, extent(&v, id).start, 2..3))
                    .collect::<Vec<_>>()
            );
        }
        v.set_chat_blocks(HashMap::from([(0, false)]));
        v.snapshot_lines(0); // No terminal cell for the arrow.
        assert_eq!(v.fold_indicators().count(), 0);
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
        assert_eq!(text.matches("▾").count(), 1, "{text}");
        assert!(!text.contains("Read"), "{text}");
        assert!(v.chat_block_is_selectable(0));
        assert!((1..5).all(|id| !v.chat_block_is_selectable(id)));
        assert_eq!(
            v.fold_indicators().collect::<Vec<_>>(),
            [(0, extent(&v, 0).start, 2..3)]
        );
    }
}

#[test]
fn correspondence_colors_follow_sender_ids_through_folds_renames_and_older_pages() {
    let mail = |id, sender: &str, label, origin| {
        let text =
            demi_protocol::envelope::format_agent_message(label, &sender.into(), "A **note**.");
        msg(
            true,
            id,
            &text,
            DemiMeta {
                origin: Some(origin),
                ..Default::default()
            },
        )
    };
    let entries = [
        mail("u1", "lead", "Old Name", Origin::Agent),
        mail("u2", "upstream", "Director", Origin::Director),
        mail("u3", "other", "Old Name", Origin::Agent),
        mail("u4", "fourth", "Fourth", Origin::Agent),
        // Only typed provenance supplies the sender here, not a name or ID in the body.
        tool(
            "wait",
            &result_text("A result.").replace("id=\"lead\"", "id=\"other\""),
            true,
        ),
        source("push", "A later result."),
        reply("a", "push", "Own response."),
        mail("u5", "lead", "New Name", Origin::Agent),
    ];
    let mut v = TranscriptView::from_entries(&entries);
    let colors = |v: &TranscriptView, offset| {
        std::array::from_fn::<_, 8, _>(|i| {
            let id = i as ItemId + offset;
            let range = extent(v, id);
            let start = v.chat_heading_row(id).unwrap_or(range.start);
            let rows = v.lines(start, range.end - start);
            let color = rows[0].spans[0].style.fg.unwrap();
            assert!(matches!(color, Color::Rgb(..)));
            assert!(rows[0].spans.iter().skip(1).any(|s| {
                s.style.fg == Some(color) && s.style.add_modifier.contains(Modifier::BOLD)
            }));
            assert!(rows.iter().all(|row| row.spans[0].style.fg == Some(color)));
            color
        })
    };
    general(&mut v, "Parent", "New Name", false);
    v.set_chat_blocks([(4, false), (5, false), (6, false)].into());
    let rows = v.snapshot_lines(80);
    let expected = colors(&v, 0);
    assert_eq!(expected.into_iter().collect::<HashSet<_>>().len(), 5);
    for i in [4, 5, 7] {
        assert_eq!(expected[i], expected[0]);
    }
    let body = &rows[extent(&v, 0).start + 1];
    assert!(body.spans.iter().skip(1).all(|s| s.style.fg.is_none()));
    v.toggle(0);
    for all in [true, false] {
        general(&mut v, "Renamed parent", "Renamed child", all);
        let rows = v.snapshot_lines(24);
        assert_eq!(colors(&v, 0), expected);
        assert_eq!(v.local_message_fold(0), Some(true));
        assert_eq!(v.local_message_fold(7), Some(false));
        if all {
            assert!(rows[extent(&v, 4).start].to_string().contains("wait"));
            assert_eq!(v.chat_heading_row(4), Some(extent(&v, 4).start + 1));
        }
    }
    let mut older = vec![mail("older", "older", "Another", Origin::Agent)];
    older.extend(entries);
    v.reset_entries(&older);
    v.general_scope(Some((&lane().root_id, "Parent", HashMap::new(), false)));
    v.set_chat_blocks([(5, true), (6, true), (7, true)].into());
    assert!(
        plain(&v.snapshot_lines(80))
            .join("\n")
            .contains("Child lead")
    );
    assert_eq!(colors(&v, 1), expected);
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
        assert_eq!(lines[mail.start].to_string(), "│ ▾ review & co� · message");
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
        assert_eq!(
            v.fold_indicators().collect::<Vec<_>>(),
            [(0, mail.start, 2..3), (1, extent(&v, 1).start, 2..3)]
        );
        assert!((0..entries.len() as ItemId).all(|id| !v.chat_block_is_selectable(id)));
        assert!((0..entries.len() as ItemId).all(|id| v.general_link(id).is_none()));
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
    assert_eq!(rows[1].to_string(), "│ ▾ Atlas · wait result");
    assert_eq!(v.fold_indicators().collect::<Vec<_>>(), [(0, 1, 2..3)]);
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
    assert_eq!(v.fold_indicators().collect::<Vec<_>>(), [(0, 1, 2..3)]);
    assert!(v.click(0)); // Still selectable, but do not secretly toggle hidden raw output.
    assert!(v.expanded.contains(&0));
    v.set_chat_blocks(HashMap::from([(0, false)]));
    assert!(v.snapshot_lines(80).len() > 2);
    assert!(v.click(0));
    assert_eq!(v.snapshot_lines(80).len(), 3);
    v.prepare(2);
    assert_eq!(v.fold_indicators().collect::<Vec<_>>(), [(0, 1, 1..2)]);
    v.prepare(0);
    assert_eq!(v.fold_indicators().count(), 0);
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
    assert!(folded.contains("▾ Atlas"), "{folded}");
    assert!(folded.contains("▸ Demi · re Atlas"), "{folded}");
    assert!(
        !folded.contains("full response") && !folded.contains("second paragraph"),
        "{folded}"
    );

    v.set_chat_blocks(HashMap::from([(0, None), (1, Some(false))]));
    let open = plain(&v.snapshot_lines(60)).join("\n");
    assert!(open.contains("▾ Demi · re Atlas"), "{open}");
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
    assert!(drawn.contains("▾ Atlas"), "{drawn}");
    assert!(drawn.contains("▾ Atlas · turn 7"), "{drawn}");
    // The selected agent's indexed fallback doesn't borrow color from a matching name.
    assert_eq!(rail(&v, fallback_id), Some(Color::Rgb(180, 99, 122)));
    assert_ne!(rail(&v, fallback_id), rail(&v, 0));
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
    assert!(!visible.contains("▾"));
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
