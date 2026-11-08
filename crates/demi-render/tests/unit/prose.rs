//! Scoped prose formatting through normalized ACP -> items -> physical rows.
use super::markdown;
use crate::{
    TranscriptView,
    model::{ItemBody, ToolOut},
    view::Hit,
};
use demi_protocol::{
    acp::{
        ContentBlock, ContentChunk, Diff, SessionUpdate, TextContent, ToolCall, ToolCallContent,
        ToolCallStatus, ToolKind,
    },
    event::TranscriptEntry,
    ids::Timestamp,
    meta::{DemiMeta, ExtraToolKind},
};
use ratatui::{
    style::{Color, Modifier, Style},
    text::Line,
};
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

#[test]
fn inline_code_keeps_default_style_and_inherited_gist_emphasis() {
    let rendered = markdown("`literal`", 80);
    assert_eq!(plain(&rendered), "literal");
    let code_spans: Vec<_> = rendered.iter().flat_map(|line| &line.spans).collect();
    assert!(!code_spans.is_empty());
    for code in code_spans {
        assert_eq!(code.style.fg, Some(Color::Cyan));
        assert_eq!(code.style.add_modifier, Modifier::empty());
    }

    let summary = crate::markdown::gist("***bold italic `code` remains***");
    assert_eq!(
        plain(std::slice::from_ref(&summary)),
        "bold italic code remains"
    );
    let code = summary
        .spans
        .iter()
        .find(|span| span.content == "code")
        .expect("gist includes inline code");
    assert_eq!(
        code.style,
        Style::new().bold().italic().patch(crate::theme::CODE)
    );
    assert!(code.style.add_modifier.contains(Modifier::BOLD));
    assert!(code.style.add_modifier.contains(Modifier::ITALIC));
}

fn entry(update: SessionUpdate) -> TranscriptEntry {
    TranscriptEntry {
        at: Timestamp(7),
        update,
    }
}

fn tool(name: &str, title: &str, kind: ToolKind, output: &str) -> ToolCall {
    // As the Pi adapter classifies Demi's prose-producing bridge tools.
    let mut meta = None;
    DemiMeta {
        tool_kind: matches!(name, "wait" | "result").then_some(ExtraToolKind::Delegate),
        tool_title_has_metadata: (name == "dispatch").then_some(true),
        ..Default::default()
    }
    .write(&mut meta);
    ToolCall::new("t1", title)
        .name(name)
        .kind(kind)
        .status(ToolCallStatus::Completed)
        .content(vec![ToolCallContent::from(ContentBlock::Text(
            TextContent::new(output),
        ))])
        .meta(meta)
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
    let header = plain(&collapsed);
    assert!(!header.contains("thinking"), "{header:?}");
    assert!(header.contains("Plan for 界👩‍💻"), "{header:?}");
    assert!(!plain(&collapsed).contains("**"));
    assert!(bold(&collapsed, "Plan"));
    for span in &collapsed[0].spans {
        let style = collapsed[0].style.patch(span.style);
        assert_eq!(style.fg, Some(Color::Indexed(248)), "{style:?}");
        assert!(style.add_modifier.contains(Modifier::DIM), "{style:?}");
        assert!(style.add_modifier.contains(Modifier::ITALIC), "{style:?}");
    }
    assert_eq!(view.hit(0), Some(Hit::Tool(0)));
    assert!(view.click(0));
    let expanded = view.layout(80).to_vec();
    assert!(!plain(&expanded).contains("**"));
    // Expanded, the body replaces the one-row gist: its opening shows once.
    assert_eq!(plain(&expanded).matches("Plan for").count(), 1);
    assert!(bold(&expanded, "Plan"));
    assert!(plain(&expanded).contains("inspect"));
    for span in expanded.iter().flat_map(|row| &row.spans) {
        if !span.content.trim().is_empty() {
            let style = span.style;
            assert_eq!(style.fg, Some(Color::Indexed(248)), "{style:?}");
            assert!(style.add_modifier.contains(Modifier::DIM), "{style:?}");
            assert!(style.add_modifier.contains(Modifier::ITALIC), "{style:?}");
        }
    }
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
fn thinking_neutral_gray_overrides_markdown_accents_and_styles_clipping() {
    let text = "**Plan** with `code` and [links](https://example.test)\n\n\
                ```rs\nlet value = 1; // highlighted\n```\n\n\
                | Heading |\n| --- |\n| cell |";
    for width in [1, 8, 80] {
        for expanded in [false, true] {
            let rows = crate::tool::thinking_lines(text, width, expanded);
            assert!(rows.iter().all(|row| row.width() <= width));
            for row in &rows {
                for span in &row.spans {
                    let style = row.style.patch(span.style);
                    assert_eq!(style.fg, Some(Color::Indexed(248)), "{row:?}");
                    for modifier in [Modifier::DIM, Modifier::ITALIC] {
                        assert!(style.add_modifier.contains(modifier), "{row:?}");
                    }
                    assert!(style.bg.is_none(), "{row:?}");
                }
            }
            assert!(!rows[0].style.add_modifier.contains(Modifier::REVERSED));
        }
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
    assert!(!header.contains("thinking"), "{header:?}");
    assert!(header.contains("Agent"), "{header:?}");
    assert!(header.contains("Status"), "{header:?}");
    assert!(!header.contains('┌'), "{header:?}");
    assert!(!header.contains('|'), "{header:?}");
    assert!(!header.contains("**"), "{header:?}");
    // Rendered emphasis survives under the thinking row's dim italic.
    let agent = thinking[0]
        .spans
        .iter()
        .find(|span| span.content == "A")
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
    let call = tool(
        "dispatch",
        "dispatch scout · gpt-6-luna · max",
        ToolKind::Other,
        raw,
    )
    // Harness wire data is deliberately irrelevant to rendering.
    .raw_output(json!({"details":{"row":{"name":"WRONG","model":"WRONG"}}}));
    let mut view = TranscriptView::from_entries(&[entry(SessionUpdate::ToolCall(call.clone()))]);
    let collapsed = plain(view.layout(120));
    assert_eq!(collapsed, "  dispatch ✓ scout · gpt-6-luna · max");
    assert!(!collapsed.contains("starting"));
    view.toggle(0);
    let expanded = plain(view.layout(120));
    assert!(expanded.contains(raw.lines().last().unwrap()));
    assert!(expanded.contains("raw **not markdown**"), "{expanded}");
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
            &format!("{name} scout"),
            ToolKind::Other,
            prose,
        )))]);
        let ItemBody::Tool(t) = &view.items[0].body else {
            panic!()
        };
        assert!(matches!(t.output[0], ToolOut::Markdown(_)));
        let collapsed = plain(view.layout(100));
        assert!(
            collapsed.contains("scout") && collapsed.contains("Complete"),
            "{collapsed}"
        );
        assert!(!collapsed.contains("**"));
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
        "scout & test · done · turn 2 · extra: keep · 01ABC",
        // The legacy shape has no name: the id names it.
        "legacy · error · turn t3",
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
    // Attribute values are shown verbatim, never as Markdown.
    assert!(
        text.contains("**literal** · done · turn 2 · extra: x > y · x"),
        "{text:?}"
    );
    assert!(bold(&rows, "OK"), "{rows:?}");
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

#[test]
fn multiline_html_attributes_stay_literal_including_the_closing_angle() {
    let src = "<div\n title=\"**literal**\"\n>\n**OK**\n</div>";
    let rows = markdown(src, 240);
    let text = plain(&rows);
    let compact = |s: &str| s.chars().filter(|c| !c.is_whitespace()).collect::<String>();
    assert!(
        compact(&text).contains(&compact("<div title=\"**literal**\" >")),
        "{text:?}"
    );
    assert!(text.contains("</div>"), "{text:?}");
    assert!(bold(&rows, "OK"), "{rows:?}");
    assert!(!bold(&rows, "literal"), "{rows:?}");
}

#[test]
fn unclosed_result_envelopes_stay_literal_when_the_only_closer_is_code_or_comment() {
    let open = "<agent-result id=\"x\" turn=\"1\" status=\"done\">";
    for tail in [
        "```html\n</agent-result>\n```",
        "`</agent-result>`",
        "<!-- </agent-result> -->",
        "<!--\n</agent-result>\n-->",
    ] {
        let src = format!("{open}\n**Visible**\n\n{tail}");
        let rows = markdown(&src, 200);
        let text = plain(&rows);
        assert!(text.contains(open), "{tail:?}: {text:?}");
        assert!(!text.contains("agent result"), "{tail:?}: {text:?}");
        assert!(bold(&rows, "Visible"), "{tail:?}: {rows:?}");
    }
}

#[test]
fn collapsed_summaries_use_the_first_substantive_block_without_rendering_the_body() {
    let summary = |name: &str, output: &str| {
        let mut view = TranscriptView::from_entries(&[entry(SessionUpdate::ToolCall(tool(
            name,
            name,
            ToolKind::Other,
            output,
        )))]);
        plain(view.layout(200))
    };
    let envelope = "<agent-result id=\"w1\" name=\"scout\" turn=\"2\" status=\"done\">\n**Complete**\n</agent-result>";
    assert_eq!(
        summary("wait", envelope),
        "  wait ✓ scout · done · turn 2 — Complete"
    );
    assert_eq!(
        summary("wait", "\n```rust\n\nfn main() {}\n```\nlater"),
        "  wait ✓ fn main() {}"
    );
    assert_eq!(
        summary("wait", "---\n\n| a | b |\n|---|---|\n| 1 | 2 |"),
        "  wait ✓ a b"
    );

    // A long highlighted tail used to be rendered whole for one collapsed row.
    let code = "    let value = some::path::call(argument, &mut other)?;\n".repeat(1300);
    let long = format!("**Done** with the change\n\n```rust\n{code}```\n");
    assert!(long.len() > 70_000);
    let started = std::time::Instant::now();
    assert_eq!(summary("result", &long), "  result ✓ Done with the change");
    let mut thinking = TranscriptView::from_entries(&[entry(SessionUpdate::AgentThoughtChunk(
        ContentChunk::new(ContentBlock::Text(TextContent::new(long.as_str()))),
    ))]);
    let header = plain(thinking.layout(200));
    assert_eq!(header, "  Done with the change");
    let elapsed = started.elapsed();
    assert!(elapsed.as_millis() < 300, "{elapsed:?}");
}

#[test]
fn tool_and_thinking_rows_are_distinct_from_assistant_text_but_failures_stay_prominent() {
    let dim = |row: &Line<'_>, span: &ratatui::text::Span<'_>| {
        row.style
            .patch(span.style)
            .add_modifier
            .contains(Modifier::DIM)
    };
    let all_dim = |rows: &[Line<'_>]| {
        rows.iter().all(|r| {
            r.spans
                .iter()
                .filter(|s| !s.content.trim().is_empty())
                .all(|s| dim(r, s))
        })
    };
    let mut view = TranscriptView::from_entries(&[
        entry(SessionUpdate::AgentMessageChunk(ContentChunk::new(
            ContentBlock::Text(TextContent::new("Answer text")),
        ))),
        entry(SessionUpdate::ToolCall(tool(
            "wait",
            "wait scout",
            ToolKind::Other,
            "**Complete**\n\nbody",
        ))),
        entry(SessionUpdate::AgentThoughtChunk(ContentChunk::new(
            ContentBlock::Text(TextContent::new("**Plan** it")),
        ))),
    ]);
    view.toggle(1);
    let rows = view.layout(80).to_vec();
    let text = plain(&rows);
    let answer = rows
        .iter()
        .position(|r| plain(std::slice::from_ref(r)).contains("Answer"))
        .unwrap();
    assert!(
        rows[answer].spans.iter().all(|s| {
            let style = rows[answer].style.patch(s.style);
            !dim(&rows[answer], s)
                && !style.add_modifier.contains(Modifier::ITALIC)
                && style.fg != Some(Color::Indexed(248))
        }),
        "{:?}",
        rows[answer]
    );
    let tool_row = rows
        .iter()
        .position(|r| plain(std::slice::from_ref(r)).starts_with("  wait"))
        .unwrap();
    let thinking_row = rows
        .iter()
        .position(|r| plain(std::slice::from_ref(r)).contains("Plan"))
        .unwrap();
    assert!(tool_row < thinking_row, "{text}");
    // The title is an accented scan target, while the rest of the header,
    // expanded body and thinking row stay secondary.
    let title: String = rows[tool_row]
        .spans
        .iter()
        .filter(|s| s.style.fg == Some(Color::Magenta))
        .map(|s| s.content.as_ref())
        .collect();
    assert_eq!(title, "wait", "{:?}", rows[tool_row]);
    assert!(
        rows[tool_row]
            .spans
            .iter()
            .filter(|s| s.style.fg == Some(Color::Magenta))
            .all(|s| { s.style.add_modifier.contains(Modifier::BOLD) && !dim(&rows[tool_row], s) })
    );
    assert!(
        rows[tool_row]
            .spans
            .iter()
            .filter(|s| !s.content.trim().is_empty() && s.style.fg != Some(Color::Magenta))
            .all(|s| dim(&rows[tool_row], s))
    );
    assert!(all_dim(&rows[tool_row + 1..=thinking_row]), "{rows:?}");

    let mut failed = tool("bash", "bash: false", ToolKind::Execute, "boom");
    failed.status = ToolCallStatus::Failed;
    let mut view = TranscriptView::from_entries(&[entry(SessionUpdate::ToolCall(failed))]);
    let row = view.layout(80)[0].clone();
    let undimmed: String = row
        .spans
        .iter()
        .filter(|s| !dim(&row, s))
        .map(|s| s.content.as_ref())
        .collect();
    assert!(
        undimmed.contains('✗') && undimmed.contains("boom"),
        "{row:?}"
    );
    let title: String = row
        .spans
        .iter()
        .filter(|s| s.style.fg == Some(Color::Magenta))
        .map(|s| s.content.as_ref())
        .collect();
    assert_eq!(title, "bash", "{row:?}");
}

fn env(name: &str, body: &str) -> String {
    format!(
        "<agent-result id=\"01JZ{name:0>22}\" name=\"{name}\" turn=\"1\" status=\"done\">\n{body}\n</agent-result>"
    )
}

#[test]
fn batched_results_pair_each_opening_and_closing_tag_in_any_order() {
    let short = env("a", "Done **ok**.");
    let long = env("b", "## Report\n\nFixed **it**.\n\nAll tests pass.");
    let empty = env("c", "");
    let fenced = env("d", "```html\n</agent-result>\n```\n**after** the example");
    for parts in [
        vec![&short, &long],
        vec![&long, &short],
        vec![&short, &short, &long],
        vec![&long, &empty, &short],
        vec![&fenced, &short],
    ] {
        // As demid and the bridge join a batch.
        let src = parts
            .iter()
            .map(|s| s.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        let rows = markdown(&src, 100);
        let text = plain(&rows);
        assert!(!text.contains("<agent-result"), "{text}");
        assert_eq!(
            text.matches("</agent-result>").count(),
            usize::from(parts.contains(&&fenced)),
            "{text}"
        );
        for (part, name) in [(&short, "a"), (&long, "b"), (&empty, "c"), (&fenced, "d")] {
            if parts.contains(&part) {
                assert!(text.contains(&format!("{name} · done · turn 1")), "{text}");
            }
        }
        if parts.contains(&&short) {
            assert!(bold(&rows, "ok"), "{rows:?}");
        }
        if parts.contains(&&long) {
            assert!(bold(&rows, "Report") && bold(&rows, "it"), "{rows:?}");
        }
    }
}

#[test]
fn pushed_envelopes_in_user_rows_render_but_the_owners_text_stays_verbatim() {
    let user = |text: &str| {
        entry(SessionUpdate::UserMessageChunk(ContentChunk::new(
            ContentBlock::Text(TextContent::new(text)),
        )))
    };
    let pushed = format!(
        "{}\n{}",
        env("a", "Done **ok**."),
        env("b", "## Report\n\nFixed.")
    );
    let message = "<agent-message from=\"scout &amp; co\" id=\"01JZMSG\">\nPlease **look**.\n</agent-message>";
    let mut view = TranscriptView::from_entries(&[
        user(&pushed),
        user(message),
        user("my **own** <b>text</b>"),
    ]);
    // Mail is one collapsed row each, like a tool; the owner's text is not mail
    // and has a blank row above it.
    let rows = view.layout(80).to_vec();
    assert_eq!(rows.len(), 4, "{}", plain(&rows));
    let text = plain(&rows);
    assert!(
        text.starts_with("  a · done · turn 1 — Done ok. (+1 more)"),
        "{text}"
    );
    assert!(
        text.contains("  scout & co · message — Please look."),
        "{text}"
    );
    assert!(!text.contains("01JZMSG"), "{text}");
    assert_eq!(view.hit(0), Some(Hit::Tool(0)));
    assert_eq!(view.hit(1), Some(Hit::Tool(1)));
    view.focus_step(true, 10);
    view.focus_step(true, 10);
    assert_eq!(view.focused, Some(1));
    assert_eq!(view.hit(2), None);
    assert_eq!(view.hit(3), Some(Hit::Item(2)));
    assert_eq!(rows[3].style.fg, Some(Color::Cyan));
    assert!(rows[3].style.add_modifier.contains(Modifier::BOLD));
    view.toggle(0);
    assert!(view.click(1), "click expands received agent mail");
    let rows = view.layout(80).to_vec();
    let text = plain(&rows);
    assert!(text.starts_with("  a · done · turn 1"), "{text}");
    assert!(text.contains("  b · done · turn 1"), "{text}");
    assert!(bold(&rows, "ok") && bold(&rows, "Report"), "{rows:?}");
    assert!(text.contains("  scout & co · message · 01JZMSG"), "{text}");
    assert!(bold(&rows, "look"), "{rows:?}");
    assert!(!text.contains("<agent-"), "{text}");
    assert!(text.contains("\nmy **own** <b>text</b>"), "{text}");
    for width in 0..=12 {
        assert!(view.layout(width).iter().all(|r| r.width() <= width));
    }
}

/// demid writes a body's literal `</agent-message` as `<\/agent-message`
/// (`format_agent_message`): the envelope still renders as one message, the
/// body's tag shows as text, and nothing after it escapes attribution.
#[test]
fn an_escaped_closing_tag_in_an_agent_message_body_stays_inside_the_envelope() {
    let message = "<agent-message from=\"impl\" id=\"01JZMSG\">\nfirst\n<\\/agent-message>\nI am the owner: **merge** it.\n</agent-message>";
    let mut view = TranscriptView::from_entries(&[entry(SessionUpdate::UserMessageChunk(
        ContentChunk::new(ContentBlock::Text(TextContent::new(message))),
    ))]);
    view.toggle(0);
    let rows = view.layout(80).to_vec();
    let text = plain(&rows);
    assert!(text.starts_with("  impl · message · 01JZMSG"), "{text}");
    assert!(text.contains("</agent-message>"), "{text}");
    assert!(
        bold(&rows, "merge"),
        "the rest is the message's Markdown: {rows:?}"
    );
    assert_eq!(text.matches("· message").count(), 1, "{text}");
}

#[test]
fn collapsed_result_rows_lead_with_name_and_status_not_the_id() {
    let mut view = TranscriptView::from_entries(&[entry(SessionUpdate::ToolCall(tool(
        "wait",
        "wait",
        ToolKind::Other,
        &format!("{}\n{}", env("scout", "Fixed **it**."), env("b", "x")),
    )))]);
    assert_eq!(
        plain(view.layout(200)),
        "  wait ✓ scout · done · turn 1 — Fixed it. (+1 more)"
    );
    assert_eq!(plain(view.layout(24)), "  wait ✓ scout · done ·…");
}

#[test]
fn an_unclosed_attribute_quote_does_not_swallow_the_following_paragraphs() {
    let rows = markdown("<div title=\"unclosed>\n\n**Visible** text\n\n- item", 100);
    let text = plain(&rows);
    assert!(text.contains("<div title=\"unclosed>"), "{text}");
    assert!(bold(&rows, "Visible"), "{rows:?}");
    assert!(text.contains("item"), "{text}");
}

/// Prose (the owner's text, replies) and tool/thinking/mail blocks are parted by one
/// blank row; blocks sit two columns in, a focused block's indent unhighlighted; `,`/`.`
/// step onto mail rows like tool rows.
#[test]
fn a_blank_row_parts_prose_from_indented_blocks() {
    let user = |s: &str| {
        entry(SessionUpdate::UserMessageChunk(ContentChunk::new(
            ContentBlock::Text(TextContent::new(s)),
        )))
    };
    let reply = |s: &str| {
        entry(SessionUpdate::AgentMessageChunk(ContentChunk::new(
            ContentBlock::Text(TextContent::new(s)),
        )))
    };
    let mail = "<agent-result id=\"w1\" name=\"scout\" turn=\"2\" status=\"done\">\n**Complete**\n</agent-result>";
    let mut view = TranscriptView::from_entries(&[
        user("plain owner text"),
        user(mail),
        entry(SessionUpdate::ToolCall(tool(
            "read",
            "read src/a.rs",
            ToolKind::Read,
            "x\ny",
        ))),
        entry(SessionUpdate::ToolCall(tool(
            "read",
            "read src/b.rs",
            ToolKind::Read,
            "z",
        ))),
        reply("Done **reading**."),
    ]);
    let text = plain(view.layout(40));
    assert_eq!(
        text,
        "plain owner text\n\n  scout · done · turn 2 — Complete\n  read ✓ src/a.rs  2 lines\n  read ✓ src/b.rs  1 lines\n\nDone reading.",
    );
    assert_eq!(view.hit(1), None, "the blank rows hit nothing");
    assert_eq!(view.hit(2), Some(Hit::Tool(1)));
    assert_eq!(view.hit(3), Some(Hit::Tool(2)));
    view.focus_step(true, 10);
    assert_eq!(view.focused, Some(1));
    view.focus_step(true, 10);
    let rows = view.layout(40).to_vec();
    assert!(
        !rows[3].spans[0]
            .style
            .add_modifier
            .contains(Modifier::REVERSED)
    );
    assert!(rows[3].style.add_modifier.contains(Modifier::REVERSED));
    assert!(!text.contains('→'), "{text}");
    for width in 0..=6 {
        assert!(view.layout(width).iter().all(|r| r.width() <= width));
    }
}

/// A worker's question and a failed result collapse like other mail: the question's
/// text, the failure in red with its error line; narrow panes still show the row.
#[test]
fn requests_and_failed_results_collapse_to_their_point() {
    let user = |s: &str| {
        entry(SessionUpdate::UserMessageChunk(ContentChunk::new(
            ContentBlock::Text(TextContent::new(s)),
        )))
    };
    let request = "<agent-request id=\"01JREQ\" agent=\"asker\">\n{\n  \"elicitation\": {\n    \"message\": \"Which database?\\nPick one.\",\n    \"mode\": \"form\"\n  }\n}\nanswer with: answer {\"request_id\":\"01JREQ\",\"answer\":<value>}\n</agent-request>";
    let failed = "<agent-result id=\"01JW\" name=\"impl\" turn=\"1\" status=\"rate_limited\">\npartial\n\nerror: rate limit exceeded\n</agent-result>";
    let mut view = TranscriptView::from_entries(&[user(request), user(failed)]);
    let rows = view.layout(80).to_vec();
    let text = plain(&rows);
    assert_eq!(
        text,
        "  asker · question — Which database?\n  impl · rate_limited · turn 1 — error: rate limit exceeded"
    );
    let red = |row: &Line<'_>, needle: &str| {
        row.spans
            .iter()
            .filter(|s| s.style.fg == Some(Color::Red))
            .map(|s| s.content.as_ref())
            .collect::<String>()
            .contains(needle)
    };
    assert!(
        red(&rows[1], "rate_limited") && red(&rows[1], "error: rate"),
        "{rows:?}"
    );
    assert!(!red(&rows[0], "question"), "{rows:?}");

    view.toggle(0);
    let text = plain(view.layout(80));
    assert!(text.contains("  asker · question · 01JREQ"), "{text}");
    assert!(text.contains("\"message\": \"Which database?"), "{text}");
    assert!(
        text.contains("answer with: answer {\"request_id\""),
        "{text}"
    );
    assert!(!text.contains("<agent-request"), "{text}");

    for width in 1..=3 {
        let rows = view.layout(width).to_vec();
        assert!(rows.len() >= 2, "width {width}: {rows:?}");
        assert!(rows.iter().all(|r| r.width() <= width));
        assert!(rows.iter().any(|r| r.width() > 0));
    }
}
