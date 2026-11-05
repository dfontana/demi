//! Scoped prose formatting through normalized ACP -> items -> physical rows.
use demi_protocol::{
    acp::{
        ContentBlock, ContentChunk, Diff, SessionUpdate, TextContent, ToolCall, ToolCallContent,
        ToolCallStatus, ToolKind,
    },
    event::TranscriptEntry,
    ids::Timestamp,
    meta::{DemiMeta, ExtraToolKind},
};
use demi_render::{
    Hit, TranscriptView, markdown,
    model::{ItemBody, ToolOut},
};
use ratatui::{style::Modifier, text::Line};
use serde_json::json;

fn plain(rows: &[Line<'_>]) -> String {
    rows.iter()
        .map(|l| {
            l.spans
                .iter()
                .map(|s| s.content.as_ref())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn bold(rows: &[Line<'_>], needle: &str) -> bool {
    let mut text = String::new();
    for row in rows {
        for span in &row.spans {
            if row
                .style
                .patch(span.style)
                .add_modifier
                .contains(Modifier::BOLD)
            {
                text.push_str(&span.content);
            }
        }
    }
    text.contains(needle)
}

fn entry(update: SessionUpdate) -> TranscriptEntry {
    TranscriptEntry {
        at: Timestamp(7),
        update,
    }
}

fn tool(name: &str, title: &str, kind: ToolKind, output: &str) -> ToolCall {
    ToolCall::new("t1", title)
        .name(name)
        .kind(kind)
        .status(ToolCallStatus::Completed)
        .content(vec![ToolCallContent::from(ContentBlock::Text(
            TextContent::new(output),
        ))])
}

#[test]
fn thinking_markdown_is_styled_in_both_collapsed_header_and_expanded_body() {
    let entries = [entry(SessionUpdate::AgentThoughtChunk(ContentChunk::new(
        ContentBlock::Text(TextContent::new(
            "**Plan** for 界👩‍💻\n\n- *inspect* first\n- then test",
        )),
    )))];
    let mut view = TranscriptView::from_entries(&entries);
    let collapsed = view.layout(80).to_vec();
    assert_eq!(collapsed.len(), 1);
    assert!(plain(&collapsed).contains("thinking Plan for 界👩‍💻"));
    assert!(!plain(&collapsed).contains("**"));
    assert!(bold(&collapsed, "Plan"));
    assert_eq!(view.hit(0), Some(Hit::Tool(0)));
    assert!(view.click(0));
    let expanded = view.layout(80).to_vec();
    assert!(!plain(&expanded).contains("**"));
    assert!(bold(&expanded[1..], "Plan"));
    assert!(plain(&expanded).contains("inspect"));
    for row in 0..expanded.len() {
        assert_eq!(view.hit(row), Some(Hit::Tool(0)));
    }
    view.toggle(0);
    view.focused = None;
    assert_eq!(view.layout(80), collapsed);
    for width in 0..=12 {
        view.expanded.insert(0);
        assert!(view.layout(width).iter().all(|r| r.width() <= width));
    }
}

#[test]
fn collapsed_table_only_summaries_skip_borders_for_tools_and_thinking() {
    let table = "| **Agent** | **Status** |\n| --- | --- |\n| scout | running |";
    let mut tool_view = TranscriptView::from_entries(&[entry(SessionUpdate::ToolCall(tool(
        "wait",
        "wait",
        ToolKind::Other,
        table,
    )))]);
    let tool_summary = plain(tool_view.layout(180));
    assert!(tool_summary.contains("Agent"), "{tool_summary:?}");
    assert!(tool_summary.contains("Status"), "{tool_summary:?}");
    assert!(!tool_summary.contains('┌'), "{tool_summary:?}");
    assert!(!tool_summary.contains('|'), "{tool_summary:?}");
    assert!(!tool_summary.contains("**"), "{tool_summary:?}");

    let mut thinking_view =
        TranscriptView::from_entries(&[entry(SessionUpdate::AgentThoughtChunk(
            ContentChunk::new(ContentBlock::Text(TextContent::new(table))),
        ))]);
    let thinking = thinking_view.layout(180).to_vec();
    let header = plain(&thinking);
    assert!(header.contains("thinking"), "{header:?}");
    assert!(header.contains("Agent"), "{header:?}");
    assert!(header.contains("Status"), "{header:?}");
    assert!(!header.contains('┌'), "{header:?}");
    assert!(!header.contains('|'), "{header:?}");
    assert!(!header.contains("**"), "{header:?}");
    let agent = thinking[0]
        .spans
        .iter()
        .find(|span| span.content.contains("Agent"))
        .expect("rendered table header");
    let style = thinking[0].style.patch(agent.style);
    for modifier in [Modifier::BOLD, Modifier::DIM, Modifier::ITALIC] {
        assert!(style.add_modifier.contains(modifier), "{style:?}");
    }
    for width in 0..=24 {
        assert!(
            tool_view
                .layout(width)
                .iter()
                .all(|row| row.width() <= width)
        );
        assert!(
            thinking_view
                .layout(width)
                .iter()
                .all(|row| row.width() <= width)
        );
    }
}

#[test]
fn dispatch_metadata_header_does_not_repeat_generic_success_but_keeps_raw_expansion_and_error() {
    let raw = "scout · starting · parent=director\nraw **not markdown**";
    let meta = DemiMeta {
        tool_kind: Some(ExtraToolKind::Delegate),
        ..Default::default()
    };
    let mut metadata = None;
    meta.write(&mut metadata);
    let call = tool(
        "dispatch",
        "dispatch scout · gpt-6-luna · max",
        ToolKind::Other,
        raw,
    )
    .meta(metadata)
    // Harness wire data is deliberately irrelevant to rendering.
    .raw_output(json!({"details":{"row":{"name":"WRONG","model":"WRONG"}}}));
    let mut view = TranscriptView::from_entries(&[entry(SessionUpdate::ToolCall(call.clone()))]);
    let collapsed = plain(view.layout(120));
    assert_eq!(collapsed, "dispatch ✓ scout · gpt-6-luna · max");
    assert!(!collapsed.contains("starting"));
    view.toggle(0);
    assert!(plain(view.layout(120)).contains(raw.lines().last().unwrap()));
    let mut failed = call;
    failed.status = ToolCallStatus::Failed;
    failed.content = tool(
        "dispatch",
        "dispatch",
        ToolKind::Other,
        "launch failed: no capacity",
    )
    .content;
    view.sync(&[entry(SessionUpdate::ToolCall(failed))]);
    assert!(plain(view.layout(120)).contains("launch failed: no capacity"));
    for width in 0..=16 {
        assert!(view.layout(width).iter().all(|r| r.width() <= width));
    }
}

#[test]
fn result_and_wait_prose_use_markdown_but_literal_tools_and_unknown_tools_do_not() {
    let prose = "**Complete**\n\n- verified 界👩‍💻";
    for name in ["wait", "result"] {
        let mut view = TranscriptView::from_entries(&[entry(SessionUpdate::ToolCall(tool(
            name,
            name,
            ToolKind::Other,
            prose,
        )))]);
        let ItemBody::Tool(t) = &view.items[0].body else {
            panic!()
        };
        assert!(matches!(t.output[0], ToolOut::Markdown(_)));
        assert!(!plain(view.layout(100)).contains("**"));
        view.toggle(0);
        let rows = view.layout(100).to_vec();
        assert!(bold(&rows[1..], "Complete"));
        assert!(!plain(&rows).contains("**"));
    }
    let literal = "**not bold** <agent-result id=\"x\" status=\"done\" turn=\"1\">";
    for (name, title, kind) in [
        ("read", "read example.md", ToolKind::Read),
        ("bash", "bash: echo", ToolKind::Execute),
        ("grep", "grep pattern", ToolKind::Search),
        ("edit", "edit example.md", ToolKind::Edit),
        ("unknown", "unknown", ToolKind::Other),
    ] {
        let mut view = TranscriptView::from_entries(&[entry(SessionUpdate::ToolCall(tool(
            name, title, kind, literal,
        )))]);
        view.toggle(0);
        assert!(plain(view.layout(200)).contains(literal), "{name}");
    }
    let call =
        tool("edit", "edit example.md", ToolKind::Edit, "").content(vec![ToolCallContent::Diff(
            Diff::new("example.md", literal).old_text("old".to_owned()),
        )]);
    let mut view = TranscriptView::from_entries(&[entry(SessionUpdate::ToolCall(call))]);
    view.toggle(0);
    assert!(plain(view.layout(200)).contains(literal));
}

#[test]
fn result_wrappers_preserve_metadata_and_render_inner_markdown_and_code() {
    let src = "<agent-result id=\"01ABC\" name=\"scout &amp; test\" turn=\"2\" status=\"done\" extra=\"keep\">\n**Complete**\n\n- verified 界👩‍💻\n\n```html\n<agent-result id=\"example\" turn=\"0\" status=\"done\">\n**literal**\n</agent-result>\n```\n</agent-result>\n<agent-result id=\"legacy\" status=\"error\" turn=\"t3\">\n**Diagnostic**\n</agent-result>";
    let entries = [entry(SessionUpdate::ToolCall(tool(
        "wait",
        "wait",
        ToolKind::Other,
        src,
    )))];
    let mut view = TranscriptView::from_entries(&entries);
    view.toggle(0);
    let rows = view.layout(200).to_vec();
    let text = plain(&rows);
    for value in [
        "agent result",
        "id: 01ABC",
        "name: scout & test",
        "turn: 2",
        "status: done",
        "extra: keep",
        "id: legacy",
        "status: error",
        "turn: t3",
    ] {
        assert!(text.contains(value), "missing {value}: {text}");
    }
    assert!(bold(&rows, "Complete"));
    assert!(bold(&rows, "Diagnostic"));
    // The example is literal even though it originally lay inside an opaque HTML block.
    assert!(text.contains("<agent-result id=\"example\" turn=\"0\" status=\"done\">"));
    assert!(text.contains("**literal**"));
    assert_eq!(text.matches("</agent-result>").count(), 1);
    for width in 0..=16 {
        assert!(view.layout(width).iter().all(|r| r.width() <= width));
    }
}

#[test]
fn unknown_and_malformed_html_remain_safe_visible_text_with_inner_markdown() {
    for src in [
        "<div class=\"**literal**\">\n**Visible**\n</div>",
        "<script>\n**Visible**\nalert('text only');\n</script>",
        "<agent-result broken>\n**Visible**\n</agent-result>",
        "<agent-result id=\"x\" turn=\"1\" status=\"done\">\n**Visible**",
        "<!-- literal **comment** -->\n\n**Visible**",
    ] {
        let rows = markdown(src, 200);
        let text = plain(&rows);
        assert!(text.contains(src.lines().next().unwrap()), "{text}");
        assert!(bold(&rows, "Visible"), "{src}: {rows:?}");
        for width in 0..=12 {
            assert!(markdown(src, width).iter().all(|r| r.width() <= width));
        }
    }
}

#[test]
fn multiline_html_opening_tokens_keep_their_contents_and_leave_body_markdown_active() {
    let src = "<div\n title=\"`**literal**` & more\"\n>\n**OK**\n</div>";
    let rows = markdown(src, 240);
    let text = plain(&rows);
    let compact = |s: &str| s.chars().filter(|c| !c.is_whitespace()).collect::<String>();
    let opening = "<div\n title=\"`**literal**` & more\"\n>";
    assert!(compact(&text).contains(&compact(opening)), "{text:?}");
    assert!(text.contains("</div>"), "{text:?}");
    assert!(bold(&rows, "OK"), "{rows:?}");
    assert!(!bold(&rows, "literal"), "{rows:?}");
}

#[test]
fn multiline_comments_cdata_and_processing_instructions_are_literal_tokens() {
    let tokens = [
        "<!-- first\n second `**comment**` >\n third -->",
        "<![CDATA[first\n second `**cdata**` >\n third]]>",
        "<?pi first\n second `**instruction**` >\n third?>",
    ];
    let compact = |s: &str| s.chars().filter(|c| !c.is_whitespace()).collect::<String>();
    for token in tokens {
        let src = format!("{token}\n\n**Body**");
        let rows = markdown(&src, 240);
        let text = plain(&rows);
        assert!(
            compact(&text).contains(&compact(token)),
            "{token:?}: {text:?}"
        );
        assert!(bold(&rows, "Body"), "{token:?}: {rows:?}");
        assert!(!bold(&rows, "comment"), "{rows:?}");
        assert!(!bold(&rows, "cdata"), "{rows:?}");
        assert!(!bold(&rows, "instruction"), "{rows:?}");
    }
}

#[test]
fn multiline_result_wrapper_attributes_are_scanned_to_the_closing_angle() {
    let src = "<agent-result\n id=\"x\"\n name=\"**literal**\"\n turn=\"2\"\n status=\"done\"\n extra=\"x > y\">\n**OK**\n</agent-result>";
    let rows = markdown(src, 240);
    let text = plain(&rows);
    for value in [
        "agent result",
        "id: x",
        "name: **literal**",
        "turn: 2",
        "status: done",
        "extra: x > y",
    ] {
        assert!(text.contains(value), "missing {value:?}: {text:?}");
    }
    assert!(bold(&rows, "OK"), "{rows:?}");
    assert!(!bold(&rows, "literal"), "{rows:?}");
}

#[test]
fn html_preprocessing_does_not_rewrite_code_examples_entities_or_valid_autolinks() {
    let src = "<div>\n```html\n<b>**literal**</b>\n```\n\n`<b>**inline**</b>`\n\n<https://example.com/a>\n\n<test@example.com>\n</div>";
    let rows = markdown(src, 200);
    let text = plain(&rows);
    assert!(text.contains("<b>**literal**</b>"));
    assert!(text.contains("<b>**inline**</b>"));
    assert!(text.contains("https://example.com/a"));
    assert!(text.contains("test@example.com"));
    assert!(!text.contains("<https://"));
    let linked: String = rows
        .iter()
        .flat_map(|r| &r.spans)
        .filter(|s| s.style.add_modifier.contains(Modifier::UNDERLINED))
        .map(|s| s.content.as_ref())
        .collect();
    assert!(linked.contains("example.com"));
    let raw = "```html\n<agent-result id=\"x\" turn=\"1\" status=\"done\">\n**literal** &amp;\n</agent-result>\n```";
    assert!(plain(&markdown(raw, 200)).contains("**literal** &amp;"));
    assert!(!plain(&markdown(raw, 200)).contains("agent result"));
}
