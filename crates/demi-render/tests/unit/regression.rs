use super::{markdown, stream::StreamingMarkdown};
use crate::model::*;
use crate::{TranscriptView, view::Hit};
use ratatui::backend::TestBackend;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

#[path = "../support/fixtures.rs"]
mod fixtures;

fn plain(lines: &[Line<'_>]) -> String {
    lines
        .iter()
        .map(|l| {
            l.spans
                .iter()
                .map(|s| s.content.as_ref())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}
fn physical(lines: &[Line<'_>], width: usize) {
    for line in lines {
        assert!(line.width() <= width, "width {width}: {line:?}");
        assert!(
            line.spans
                .iter()
                .all(|s| !s.content.chars().any(char::is_control)),
            "control: {line:?}"
        );
    }
}

fn test_backend_rows(lines: &[Line<'_>], width: usize) -> Vec<String> {
    test_backend_cells(lines, width)
        .into_iter()
        .map(|cells| {
            let mut row = String::new();
            for symbol in cells {
                row.push_str(&symbol);
            }
            row.trim_end().to_owned()
        })
        .collect()
}

fn test_backend_buffer(lines: &[Line<'_>], width: usize) -> ratatui::buffer::Buffer {
    let mut terminal =
        ratatui::Terminal::new(TestBackend::new(width as u16, lines.len() as u16)).unwrap();
    terminal
        .draw(|frame| frame.render_widget(Paragraph::new(lines.to_vec()), frame.area()))
        .unwrap();
    terminal.backend().buffer().clone()
}

fn test_backend_cells(lines: &[Line<'_>], width: usize) -> Vec<Vec<String>> {
    if width == 0 || lines.is_empty() {
        return Vec::new();
    }
    let buffer = test_backend_buffer(lines, width);
    (0..lines.len())
        .map(|y| {
            (0..width)
                .map(|x| buffer[(x as u16, y as u16)].symbol().to_owned())
                .collect()
        })
        .collect()
}

// The former body_gfx pipeline, kept in tests as a visible-output oracle for wrapped strings.
fn legacy_cap_and_truncate(
    mut lines: Vec<Line<'static>>,
    width: usize,
    from_end: bool,
) -> Vec<Line<'static>> {
    const BODY_CAP: usize = 40;
    if lines.len() > BODY_CAP {
        let hidden = lines.len() - BODY_CAP;
        let note = Line::from(Span::styled(
            format!(
                "{} {hidden} more rows (attach for full output)",
                crate::theme::ELLIPSIS
            ),
            crate::theme::MUTED,
        ));
        if from_end {
            lines.drain(..hidden);
            lines.insert(0, note);
        } else {
            lines.truncate(BODY_CAP);
            lines.push(note);
        }
    }
    lines
        .into_iter()
        .map(|line| crate::wrap::truncate(line, width))
        .collect()
}

fn legacy_wrapped_body(
    text: &str,
    exit_code: Option<i32>,
    width: usize,
    from_end: bool,
) -> Vec<Line<'static>> {
    if width == 0 {
        return Vec::new();
    }
    let indent = width.saturating_sub(1).min(crate::tool::BLOCK_INDENT);
    let inner_width = width - indent;
    let mut lines: Vec<_> = text
        .lines()
        .flat_map(|line| {
            crate::wrap::wrap_line(
                Line::from(line.to_string()).style(crate::theme::MUTED),
                inner_width,
            )
        })
        .collect();
    if let Some(code) = exit_code.filter(|code| *code != 0) {
        lines.push(Line::from(Span::styled(
            format!("exit {code}"),
            crate::theme::FAILURE,
        )));
    }
    legacy_cap_and_truncate(lines, inner_width, from_end)
        .into_iter()
        .map(|mut line| {
            line.spans.insert(0, Span::raw(" ".repeat(indent)));
            line
        })
        .collect()
}

#[test]
fn fixture_widths_including_tiny_and_zero_are_physical_rows() {
    for make in [fixtures::pi, fixtures::claude, fixtures::dense] {
        for width in 0..=100 {
            let mut v = TranscriptView::new(make());
            for expanded in [false, true] {
                if expanded {
                    v.expanded = v.items.iter().map(|i| i.id).collect();
                }
                physical(v.layout(width), width);
                if width == 0 {
                    assert!(v.visible(100).is_empty());
                    assert_eq!(v.hit(0), None);
                }
            }
        }
    }
}

#[test]
fn graphemes_survive_wrap_truncation_and_style_boundaries() {
    let emoji = "👩‍💻";
    let line = Line::from(vec![
        Span::styled("a👩", Style::new().fg(Color::Red)),
        Span::raw("‍💻e\u{301}界"),
    ]);
    let wrapped = crate::wrap::wrap_line(line.clone(), 2);
    physical(&wrapped, 2);
    assert_eq!(
        plain(&wrapped).replace('\n', ""),
        format!("a{emoji}e\u{301}界")
    );
    assert_eq!(
        plain(&[crate::wrap::truncate(line, 4)]),
        format!("a{emoji}…")
    );
    physical(&crate::wrap::wrap_line(Line::from("界界"), 1), 1);
    assert_eq!(crate::wrap::truncate(Line::from("x"), 0).width(), 0);
}

fn test_body(
    t: &Tool,
    width: usize,
    gfx: Option<&mut crate::graphics::Gfx<'_>>,
) -> Vec<Line<'static>> {
    crate::tool::body_gfx(t, width, gfx)
        .into_iter()
        .map(|row| row.line)
        .collect()
}

#[test]
fn wrapped_body_gfx_rows_match_legacy_output_for_unicode_and_exact_fit() {
    let cases = [
        ("CJK exact fit", "界界界界", 10),
        ("combining and ZWJ", "e\u{301}👩‍💻界界", 8),
        ("tabs and controls", "A\t界\r\u{7}e\u{301}", 12),
    ];
    for (name, text, width) in cases {
        let tool = Tool {
            name: "tool".into(),
            kind: ToolKind::Execute,
            params: String::new(),
            status: ToolStatus::Done,
            output: vec![ToolOut::Text(text.into())],
            summary: None,
        };
        let actual = test_body(&tool, width, None);
        let expected = legacy_wrapped_body(text, None, width, false);
        assert_eq!(actual, expected, "{name}");
        assert_eq!(
            test_backend_rows(&actual, width),
            test_backend_rows(&expected, width),
            "{name}"
        );
        physical(&actual, width);
    }

    let exact = test_body(
        &Tool {
            name: "tool".into(),
            kind: ToolKind::Execute,
            params: String::new(),
            status: ToolStatus::Done,
            output: vec![ToolOut::Text("界界界界".into())],
            summary: None,
        },
        10,
        None,
    );
    assert_eq!(plain(&exact), "  界界界界");
    assert_eq!(exact.len(), 1);
}

#[test]
fn body_gfx_preserves_continuation_indent_combining_cell_placement() {
    let text = "  \u{200b}ःःa";
    let width = 5;
    let tool = Tool {
        name: "tool".into(),
        kind: ToolKind::Execute,
        params: String::new(),
        status: ToolStatus::Done,
        output: vec![ToolOut::Text(text.into())],
        summary: None,
    };
    let actual = test_body(&tool, width, None);
    let expected = legacy_wrapped_body(text, None, width, false);
    let expected_cells = test_backend_cells(&expected, width);
    assert_eq!(expected_cells[1][2], " ःः");
    assert_eq!(expected_cells[1][3], " ");
    assert_eq!(
        test_backend_cells(&actual, width),
        expected_cells,
        "wrap continuation spaces can resegment with following marks"
    );
    assert_eq!(
        test_backend_buffer(&actual, width),
        test_backend_buffer(&expected, width),
        "the full TestBackend buffer must match legacy truncate output"
    );
}

#[test]
fn wrapped_cross_style_zwj_grapheme_matches_legacy_backend_output() {
    let emoji = "👩‍💻";
    let source = Line::from(vec![
        Span::styled("👩", Style::new().fg(Color::Red)),
        Span::styled("‍💻", Style::new().fg(Color::Green)),
    ]);
    // Span widths count the two emoji independently; flattening finds one 2-cell grapheme.
    assert_eq!(source.width(), 4);
    let wrapped = crate::wrap::wrap_line(source, 2);
    let legacy: Vec<_> = wrapped
        .iter()
        .cloned()
        .map(|line| crate::wrap::truncate(line, 2))
        .collect();
    assert_eq!(plain(&wrapped), emoji);
    assert_eq!(wrapped[0].width(), 2);
    assert_eq!(wrapped[0].spans[0].content, emoji);
    assert_eq!(wrapped[0].spans[0].style, Style::new().fg(Color::Red));
    assert_eq!(wrapped, legacy);
    assert_eq!(
        test_backend_rows(&wrapped, 2),
        test_backend_rows(&legacy, 2)
    );
}

#[test]
fn body_gfx_zero_width_exit_code_and_capped_notice_match_legacy_output() {
    let zero_width = Tool {
        name: "tool".into(),
        kind: ToolKind::Execute,
        params: String::new(),
        status: ToolStatus::Done,
        output: vec![ToolOut::Text("界e\u{301}👩‍💻".into())],
        summary: None,
    };
    assert!(test_body(&zero_width, 0, None).is_empty());

    let terminal = Tool {
        name: "tool".into(),
        kind: ToolKind::Execute,
        params: String::new(),
        status: ToolStatus::Failed,
        output: vec![ToolOut::Terminal {
            text: "row\n".repeat(41),
            exit_code: Some(123456),
        }],
        summary: None,
    };
    let actual = test_body(&terminal, 6, None);
    let expected = legacy_wrapped_body("row\n".repeat(41).as_str(), Some(123456), 6, true);
    assert_eq!(actual, expected);
    assert_eq!(
        test_backend_rows(&actual, 6),
        test_backend_rows(&expected, 6)
    );
    assert_eq!(actual.len(), 41);
    assert_eq!(plain(&actual).lines().next(), Some("  … 2…"));
    assert_eq!(plain(&actual).lines().last(), Some("  exi…"));

    let capped_text = (0..41)
        .map(|i| format!("row{i:02}"))
        .collect::<Vec<_>>()
        .join("\n");
    let capped = Tool {
        name: "tool".into(),
        kind: ToolKind::Execute,
        params: String::new(),
        status: ToolStatus::Done,
        output: vec![ToolOut::Text(capped_text.clone())],
        summary: None,
    };
    let actual = test_body(&capped, 14, None);
    let expected = legacy_wrapped_body(&capped_text, None, 14, false);
    assert_eq!(actual, expected);
    assert_eq!(
        test_backend_rows(&actual, 14),
        test_backend_rows(&expected, 14)
    );
    assert_eq!(actual.len(), 41);
    assert!(
        plain(&actual)
            .lines()
            .last()
            .unwrap()
            .starts_with("  … 1 more")
    );
    physical(&actual, 14);
}

#[test]
fn wide_indic_graphemes_fit_hanging_indents_and_style_boundaries() {
    use unicode_width::UnicodeWidthStr;
    for g in ["श्री", "स्त्री"] {
        for marker in ["- ", "> "] {
            for width in 1..=5 {
                let rows = markdown(&format!("{marker}{g}"), width);
                physical(&rows, width);
                let expected = if g.width() <= width { g } else { "�" };
                assert_eq!(plain(&rows).matches(expected).count(), 1, "{rows:?}");
                // Split at every scalar boundary, including inside the conjunct.
                for split in g.char_indices().map(|(i, _)| i) {
                    let rows = crate::wrap::wrap_line(
                        Line::from(vec![
                            Span::raw(marker),
                            Span::styled(g[..split].to_owned(), Style::new().fg(Color::Red)),
                            Span::raw(g[split..].to_owned()),
                        ]),
                        width,
                    );
                    physical(&rows, width);
                    assert_eq!(
                        plain(&rows).replace(['\n', ' '], ""),
                        format!("{}{expected}", marker.trim()),
                        "{rows:?}"
                    );
                    let span = rows
                        .iter()
                        .flat_map(|r| &r.spans)
                        .find(|s| s.content == expected)
                        .unwrap();
                    assert_eq!(
                        span.style,
                        if split > 0 {
                            Style::new().fg(Color::Red)
                        } else {
                            Style::default()
                        }
                    );
                    assert!(
                        rows.iter()
                            .all(|r| !plain(std::slice::from_ref(r)).trim().is_empty())
                    );
                }
            }
        }
    }
    // Dropped wrap whitespace must not leave a row containing only hanging indentation.
    let rows = crate::wrap::wrap_line(Line::from("- abc    स्त्री"), 4);
    physical(&rows, 4);
    assert!(
        rows.iter()
            .all(|r| !plain(std::slice::from_ref(r)).trim().is_empty())
    );
}

#[test]
fn explicit_newlines_tabs_and_controls_do_not_create_hidden_rows() {
    let rows = crate::wrap::wrap_line(Line::from(Span::raw("first\nsecond\tvalue\r\x1b")), 12);
    physical(&rows, 12);
    assert!(plain(&rows).starts_with("first\nsecond"));
}

#[test]
fn words_are_not_broken_just_because_inline_styles_change() {
    let line = Line::from(vec![
        Span::raw("12345 "),
        Span::raw("hel"),
        Span::styled("lo", Style::new().fg(Color::Red)),
    ]);
    assert_eq!(plain(&crate::wrap::wrap_line(line, 10)), "12345 \nhello");
}

#[test]
fn terminal_buffer_rows_and_hit_map_agree_with_scroll() {
    let mut v = TranscriptView::new(fixtures::dense());
    v.layout(100);
    assert_eq!(v.hit(0), Some(Hit::Item(1)));
    assert_eq!(v.hit(1), None); // the row parting the prompt from the tools
    assert_eq!(v.hit(2), Some(Hit::Tool(2)));
    assert_eq!(v.hit(5), Some(Hit::Tool(5)));
    assert!(v.click(5));
    v.layout(100);
    assert_eq!(v.hit(6), Some(Hit::Tool(5))); // body hits its tool too
    v.scroll = 5;
    let rows = v.visible(4).to_vec();
    let mut terminal = ratatui::Terminal::new(TestBackend::new(100, 4)).unwrap();
    terminal
        .draw(|f| f.render_widget(Paragraph::new(rows.clone()), f.area()))
        .unwrap();
    for y in 0..4 {
        assert_eq!(v.hit(y), Some(Hit::Tool(5)));
        let rendered: String = (0..100)
            .map(|x| terminal.backend().buffer()[(x, y as u16)].symbol())
            .collect();
        assert_eq!(rendered.trim_end(), plain(&rows[y..y + 1]).trim_end());
    }
    v.toggle_focused();
    v.layout(100);
    assert!(!v.expanded.contains(&5));
    v.scroll = usize::MAX;
    assert!(v.visible(usize::MAX).is_empty());
    assert_eq!(v.hit(1), None);
    v.focus_step(true, 0); // minimized terminal
}

#[test]
fn cache_invalidates_for_revision_width_and_view_and_prunes_removed_items() {
    let mut v = TranscriptView::new(fixtures::dense());
    let initial = v.layout(100).to_vec();
    if let ItemBody::Tool(t) = &mut v.items[1].body {
        t.params = "changed-path".into();
    }
    v.items[1].rev += 1;
    assert_ne!(initial, v.layout(100));
    assert!(plain(v.layout(100)).contains("changed-path"));
    physical(v.layout(8), 8);
    v.items.clear();
    assert!(v.layout(100).is_empty());
    assert_eq!(v.hit(0), None);
}

#[test]
fn unchanged_layout_is_reused_and_every_view_input_invalidates_it() {
    fn fresh(v: &TranscriptView, width: usize) -> String {
        let mut items = fixtures::dense();
        if let ItemBody::Tool(t) = &mut items[1].body {
            t.params = "unrevised".into();
        }
        items.truncate(v.items.len());
        let mut f = TranscriptView::new(items);
        f.expanded = v.expanded.clone();
        f.focused = v.focused;
        plain(f.layout(width))
    }
    let mut v = TranscriptView::new(fixtures::dense());
    let initial = plain(v.layout(100));
    // A body edit without a revision bump is invisible to the cache by contract,
    // so an unchanged view proves layout() reused its rows.
    if let ItemBody::Tool(t) = &mut v.items[1].body {
        t.params = "unrevised".into();
    }
    assert_eq!(plain(v.layout(100)), initial);
    v.items[1].rev += 1;
    assert!(plain(v.layout(100)).contains("unrevised"));
    let tool = v
        .items
        .iter()
        .rposition(|i| matches!(i.body, ItemBody::Tool(_)))
        .unwrap();
    let tool = v.items[tool].id;
    for step in 0..6 {
        match step {
            0 => v.toggle(tool),
            1 => v.focused = Some(tool),
            2 => v.expanded.clear(),
            3 => v.focused = None,
            4 => v.toggle(tool),
            _ => v.items.truncate(1),
        }
        for width in [100, 30] {
            assert_eq!(
                plain(v.layout(width)),
                fresh(&v, width),
                "step {step} width {width}"
            );
        }
    }
}

#[test]
fn keyboard_focus_and_expand_work_after_reflow() {
    let mut v = TranscriptView::new(fixtures::dense());
    v.layout(100);
    v.focus_step(true, 5);
    assert_eq!(v.focused, Some(2));
    v.toggle_focused();
    assert!(v.expanded.contains(&2));
    v.layout(12);
    v.focus_step(true, 5);
    assert_eq!(v.focused, Some(3));
    v.toggle_focused();
    v.layout(12);
    assert!(v.expanded.contains(&3));
}

#[test]
fn top_level_fences_unclosed_fences_and_definitions_across_fences() {
    let src = "See [guide][g].\n\n```rust\nlet x = 1;\n```\n\n[g]: https://example.invalid/guide\n";
    let rows = markdown(src, 100);
    let text = plain(&rows);
    assert!(text.contains("https://example.invalid/guide"), "{text}");
    assert_eq!(text.matches("let x = 1;").count(), 1);
    assert!(!text.contains("[g]:"));
    for src in [
        "```rust\nlet x = 1;",
        "~~~sh\necho hi\n~~~\n\nafter",
        "```\n\nblank\n```\n\nnext",
    ] {
        physical(&markdown(src, 3), 3);
    }
}

#[test]
fn first_reference_definition_wins_across_fences_and_streaming() {
    let src = "[g]: https://first.invalid\n\nBefore [guide][g].\n\n```rust\nlet n = 1;\n```\n\n[g]: https://second.invalid\n\nAfter [guide][g].\n";
    for width in [40, 100] {
        let rendered = plain(&markdown(src, width));
        assert_eq!(
            rendered.matches("https://first.invalid").count(),
            2,
            "{rendered}"
        );
        assert!(!rendered.contains("second.invalid"), "{rendered}");
        for chunk in [1, 9] {
            check_stream(src, width, chunk);
        }
    }
}

#[test]
fn container_reference_definitions_do_not_add_phantom_content_or_unfreeze_rows() {
    for definition in [
        "> [x]: https://example.invalid\n>   \"title\"\n",
        "> [x]: https://example.invalid \"first\n> second\"\n",
        "- [x]: https://example.invalid\n    \"title\"\n",
        "> - [x]: https://example.invalid \"first\n>     second\"\n",
    ] {
        // Compare with the same container rendered without segmentation; titles are not visible.
        for src in [
            format!("See [x].\n\n{definition}"),
            format!("See [x].\n\n```text\ncode\n```\n\n{definition}"),
            format!("Safe.\n\nNext.\n\n{definition}"),
        ] {
            let unsplit = src.replace("```text\ncode\n```", "code");
            let oracle = tui_markdown::from_str(&unsplit).lines;
            for width in [40, 100] {
                let rendered = plain(&markdown(&src, width));
                assert_eq!(rendered.trim_end(), plain(&oracle).trim_end(), "{src:?}");
                for chunk in [1, 9] {
                    check_stream(&src, width, chunk);
                }
            }
        }
    }
}

#[test]
fn escaped_reference_labels_destinations_and_titles_match_parser_oracle() {
    use pulldown_cmark::{Event, Parser, Tag};
    let src = r#"Before [one][a\[b\]\\c] and [two][a&amp;b] and [three][MiXeD Label].

```text
code
```

After [one][a\[b\]\\c], [two][a&amp;b], [three][mixed label].

> [a\[b\]\\c]: <https://example.invalid/a\(b\)\<c\>\\d?x=&amp;y=&#32;&quot;>
>   "title \"quoted\" \\ &amp; &quot; first
>    second"

- [a&amp;b]: <https://example.invalid/&#10;&#13;&#9;end> 'single \'quote\' "double"'

> [MiXeD
> Label]: https://first.invalid/世界 (title \(parentheses\))

[mixed label]: https://second.invalid
"#;
    let parser = Parser::new(src);
    let oracle: Vec<_> = parser
        .filter_map(|ev| match ev {
            Event::Start(Tag::Link {
                dest_url, title, ..
            }) => Some((dest_url.into_string(), title.into_string())),
            _ => None,
        })
        .collect();
    assert_eq!(oracle.len(), 6, "test source must resolve every link");
    assert_eq!(&oracle[..3], &oracle[3..]);
    assert!(oracle[0].1.contains("\nsecond"), "{:?}", oracle[0]);
    assert_eq!(oracle[2].0, "https://first.invalid/世界");
    // Link destinations, not their source escapes, must be displayed on both sides of the fence.
    for width in [40, 100] {
        let rendered = plain(&markdown(src, width)).replace(['\n', ' '], "");
        for (dest, _) in &oracle {
            let visible: String = dest
                .chars()
                .filter(|c| !c.is_control() && *c != ' ')
                .collect();
            assert_eq!(rendered.matches(&visible).count(), 2, "{rendered}");
        }
        assert!(!rendered.contains("second.invalid"));
        assert!(!rendered.contains("title"));
        for chunk in [1, 9] {
            check_stream(src, width, chunk);
        }
    }
}

fn check_stream(src: &str, width: usize, chunk: usize) {
    let mut sm = StreamingMarkdown::new(width);
    let mut prev = Vec::new();
    let mut accumulated = String::new();
    let cuts: Vec<_> = (0..src.len())
        .step_by(chunk)
        .chain([src.len()])
        .filter(|i| src.is_char_boundary(*i))
        .collect();
    for pair in cuts.windows(2) {
        let delta = &src[pair[0]..pair[1]];
        accumulated.push_str(delta);
        let frame = sm.push(delta);
        assert!(
            frame.starts_with(&prev),
            "frozen rows changed: {accumulated:?}"
        );
        assert_eq!(frame, markdown(&accumulated, width));
        physical(&frame, width);
        assert!(sm.stable_rows() <= frame.len());
        prev = frame[..sm.stable_rows()].to_vec();
    }
    assert_eq!(sm.frame(), markdown(src, width));
}

#[test]
fn streaming_tables_fences_lists_and_unicode_match_one_shot() {
    for width in [40, 100] {
        for chunk in [1, 9] {
            check_stream(fixtures::FINAL_MD, width, chunk);
        }
    }
    for src in [
        "Intro.\n\n| A | B |\n|---|---|\n| 界 | 🎉 |\n\nTail.",
        "Intro.\n\n```rs\nlet x = 1;\n\nlet y = 2;\n```\n\nTail.",
        "Intro.\n\n- first\n\n  continuation\n\n- second\n\nTail.",
        "Heading\n=======\n\n> quoted\n>\n> continued\n\nTail.",
    ] {
        for width in [24, 40, 100] {
            for chunk in [1, 9] {
                check_stream(src, width, chunk);
            }
        }
    }
}

#[test]
fn streaming_holds_back_links_that_later_definitions_can_change() {
    for src in [
        "Safe.\n\nSee [guide][g].\n\nTail.\n\n[g]: https://example.invalid\n",
        "Safe.\n\nA note[^n].\n\nTail.\n\n[^n]: Later definition.\n",
        "Safe.\n\n```rs\nlet x = 1;\n```\n\nSee [g].\n\n[g]: https://example.invalid\n",
    ] {
        for width in [40, 100] {
            for chunk in [1, 9] {
                check_stream(src, width, chunk);
            }
        }
    }
    let mut sm = StreamingMarkdown::new(40);
    sm.push("Safe.\n\nNext.");
    assert!(sm.stable_rows() > 0);
}

#[test]
fn diff_counts_colours_noop_new_file_and_missing_newline() {
    assert_eq!(crate::diff::counts("a\nb\n", "a\nc\nd\n"), (2, 1));
    assert!(crate::diff::diff_lines("x.rs", Some("a\n"), "a\n", 40).is_empty());
    let rows = crate::diff::diff_lines("x.rs", Some("let a = 1;"), "let a = 2;\n", 40);
    assert!(plain(&rows).contains("No newline at end of file"));
    let gutter = |sign: &str| {
        rows.iter()
            .flat_map(|l| &l.spans)
            .find(|s| s.content == sign)
            .and_then(|s| s.style.fg)
    };
    assert_eq!(gutter("-"), Some(Color::Red));
    assert_eq!(gutter("+"), Some(Color::Green));
    physical(
        &crate::diff::diff_lines("new.rs", None, "fn main() {}\n", 2),
        2,
    );
}

#[test]
fn mermaid_fallbacks_are_width_bounded_and_do_not_dump_model() {
    for width in [1, 40, 100] {
        let lines = markdown(fixtures::MERMAID_MD, width);
        physical(&lines, width);
        assert!(!plain(&lines).contains("model.nodes["));
    }
    let rows = markdown("```mermaid\npie\n  title Unsupported\n```", 100);
    assert!(plain(&rows).contains("showing source"));
}

#[test]
fn every_collapsed_tool_is_one_row_and_long_body_notices_fit() {
    for item in fixtures::dense() {
        if let ItemBody::Tool(tool) = item.body {
            for width in [1, 12, 40, 100] {
                let rows = crate::tool::tool_lines_gfx(&tool, width, false, None);
                assert_eq!(rows.len(), 1);
                physical(
                    &rows.into_iter().map(|row| row.line).collect::<Vec<_>>(),
                    width,
                );
                physical(
                    &crate::tool::body_gfx(&tool, width, None)
                        .into_iter()
                        .map(|row| row.line)
                        .collect::<Vec<_>>(),
                    width,
                );
            }
        }
    }
}

#[test]
fn focused_multiline_blocks_only_highlight_their_first_row() {
    struct Case {
        name: &'static str,
        body: fn() -> ItemBody,
    }
    let cases = [
        Case {
            name: "tool",
            body: || {
                ItemBody::Tool(Tool {
                    name: "bash".into(),
                    kind: ToolKind::Other,
                    params: "$ command".into(),
                    status: ToolStatus::Done,
                    output: vec![ToolOut::Text(
                        "first output line\nsecond output line".into(),
                    )],
                    summary: Some("complete".into()),
                })
            },
        },
        Case {
            name: "thinking",
            body: || ItemBody::Thinking {
                text: "First thought.\n\nSecond thought.".into(),
            },
        },
        Case {
            name: "mail",
            body: || ItemBody::Mail("First paragraph.\n\nSecond paragraph.".into()),
        },
    ];

    for Case {
        name,
        body: make_body,
    } in cases
    {
        for width in [1, 2, 3, 4, 8, 40] {
            let item = || Item {
                id: 0,
                rev: 0,
                body: make_body(),
            };
            let mut unfocused = TranscriptView::new(vec![item()]);
            unfocused.expanded.insert(0);
            let unfocused_rows = unfocused.layout(width).to_vec();

            let mut focused = TranscriptView::new(vec![item()]);
            focused.expanded.insert(0);
            focused.focused = Some(0);
            let focused_rows = focused.layout(width).to_vec();

            let expands_to_multiple_rows = name != "mail" || width == 3 || width >= 5;
            assert!(
                !expands_to_multiple_rows || focused_rows.len() > 1,
                "expected expanded {name} to produce multiple rows at width {width}: {}",
                plain(&focused_rows)
            );
            assert_eq!(
                plain(&focused_rows),
                plain(&unfocused_rows),
                "{name}, {width}"
            );
            physical(&focused_rows, width);
            physical(&unfocused_rows, width);
            assert_eq!(focused_rows.len(), unfocused_rows.len(), "{name}, {width}");

            for (index, (focused_row, plain_row)) in
                focused_rows.iter().zip(&unfocused_rows).enumerate()
            {
                let expected_style = if index == 0 {
                    plain_row.style.patch(crate::theme::HIGHLIGHT)
                } else {
                    plain_row.style
                };
                assert_eq!(
                    focused_row.style, expected_style,
                    "{name}, {width}, row {index}"
                );
                assert_eq!(
                    focused_row.spans, plain_row.spans,
                    "{name}, {width}, row {index}"
                );
                assert_eq!(
                    focused_row.style.add_modifier.contains(Modifier::REVERSED),
                    index == 0,
                    "{name}, width {width}, row {index}"
                );
            }

            if width >= crate::tool::BLOCK_INDENT + 2 {
                let padding = &focused_rows[0].spans[0];
                assert_eq!(padding.content.as_ref(), "  ", "{name}, {width}");
                assert!(
                    !focused_rows[0]
                        .style
                        .patch(padding.style)
                        .add_modifier
                        .contains(Modifier::REVERSED),
                    "the shared block indent is unhighlighted: {name}, {width}"
                );
            }
        }
    }
}

#[test]
fn named_display_tokens_keep_byte_exact_rendered_output() {
    let envelope = crate::markup::envelopes(
        "<agent-result id=\"01JZMSG\" name=\"scout\" turn=\"2\" status=\"done\">\nFixed.\n</agent-result>",
    )
    .unwrap()
    .pop()
    .unwrap();
    assert_eq!(
        plain(&[envelope.heading(true)]),
        "scout · done · turn 2 · 01JZMSG"
    );

    let pending = Tool {
        name: "read".into(),
        kind: ToolKind::Read,
        params: "src/main.rs".into(),
        status: ToolStatus::Pending,
        output: vec![],
        summary: None,
    };
    assert_eq!(
        plain(&[crate::tool::header(&pending, 100)]),
        "read ○ src/main.rs"
    );
    let running = Tool {
        name: "bash".into(),
        kind: ToolKind::Execute,
        params: "$ cargo test".into(),
        status: ToolStatus::Running,
        output: vec![],
        summary: None,
    };
    assert_eq!(
        plain(&[crate::tool::header(&running, 100)]),
        "bash ◐ $ cargo test  …"
    );

    let body = crate::tool::body_gfx(
        &Tool {
            name: "read".into(),
            kind: ToolKind::Execute,
            params: "$ cat file".into(),
            status: ToolStatus::Done,
            output: vec![ToolOut::Text("line\n".repeat(41))],
            summary: None,
        },
        100,
        None,
    );
    assert_eq!(
        plain(&body.into_iter().map(|row| row.line).collect::<Vec<_>>())
            .lines()
            .last()
            .unwrap(),
        "  … 1 more rows (attach for full output)"
    );
    assert_eq!(
        plain(&[crate::wrap::truncate(Line::from("abcdef"), 4)]),
        "abc…"
    );

    let mut notice = TranscriptView::new(vec![Item {
        id: 0,
        rev: 0,
        body: ItemBody::Notice {
            level: Level::Info,
            text: "info".into(),
        },
    }]);
    assert_eq!(plain(notice.layout(80)), "· info");
}

#[test]
fn tool_rows_are_subdued_with_a_readable_accented_title_and_semantic_status() {
    let items = fixtures::items(vec![
        ItemBody::Assistant("Agent reply stays readable.".into()),
        ItemBody::Tool(Tool {
            name: "bash".into(),
            kind: ToolKind::Execute,
            params: "$ npm test".into(),
            status: ToolStatus::Done,
            output: vec![ToolOut::Text("build output".into())],
            summary: Some("build passed".into()),
        }),
    ]);
    let mut view = TranscriptView::new(items);
    let rows = view.layout(100).to_vec();
    assert!(
        rows[0]
            .spans
            .iter()
            .all(|span| !span.style.add_modifier.contains(Modifier::DIM))
    );

    let title: Vec<_> = rows[2]
        .spans
        .iter()
        .filter(|span| span.style.fg == Some(Color::Magenta))
        .collect();
    assert_eq!(
        title
            .iter()
            .map(|span| span.content.as_ref())
            .collect::<String>(),
        "bash"
    );
    assert!(title.iter().all(|span| {
        span.style.add_modifier.contains(Modifier::BOLD)
            && !span.style.add_modifier.contains(Modifier::DIM)
    }));
    assert!(
        rows[2]
            .spans
            .iter()
            .filter(|span| !span.content.trim().is_empty() && span.style.fg != Some(Color::Magenta))
            .all(|span| span.style.add_modifier.contains(Modifier::DIM))
    );
    let output = crate::tool::body_gfx(
        match &view.items[1].body {
            ItemBody::Tool(tool) => tool,
            _ => unreachable!(),
        },
        100,
        None,
    );
    assert!(output.iter().any(|line| {
        plain(std::slice::from_ref(&line.line)).contains("build output")
            && line.line.style.add_modifier.contains(Modifier::DIM)
    }));

    for (status, icon, color, dimmed) in [
        (ToolStatus::Pending, "○", None, true),
        (ToolStatus::Running, "◐", Some(Color::Cyan), true),
        (ToolStatus::Done, "✓", Some(Color::Green), true),
        (ToolStatus::Failed, "✗", Some(Color::Red), false),
    ] {
        let tool = Tool {
            name: "bash".into(),
            kind: ToolKind::Execute,
            params: "$ npm test".into(),
            status,
            output: vec![],
            summary: Some("failure detail".into()),
        };
        let row = crate::tool::header(&tool, 100);
        let marker = row.spans.iter().find(|span| span.content == icon).unwrap();
        assert_eq!(marker.style.fg, color, "status {status:?}");
        assert_eq!(
            marker.style.add_modifier.contains(Modifier::DIM),
            dimmed,
            "status {status:?}"
        );
        if status == ToolStatus::Failed {
            let error_spans: Vec<_> = row
                .spans
                .iter()
                .filter(|span| span.style.fg == Some(Color::Red) && span.content != icon)
                .collect();
            let error_summary: String = error_spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect();
            assert_eq!(error_summary, "failure detail", "{row:?}");
            assert!(
                error_spans
                    .iter()
                    .all(|span| !span.style.add_modifier.contains(Modifier::DIM))
            );
        } else {
            assert!(
                row.spans
                    .iter()
                    .filter(|span| !span.content.trim().is_empty()
                        && span.style.fg != Some(Color::Magenta))
                    .all(|span| span.style.add_modifier.contains(Modifier::DIM))
            );
        }
    }
}

/// The only blank rows between items part prose from a run of tool/thinking rows.
#[test]
fn a_blank_row_parts_prose_from_blocks_and_nothing_else() {
    let mut v = TranscriptView::new(fixtures::dense());
    let rows = v.layout(100).to_vec();
    let gaps: Vec<usize> = (0..rows.len()).filter(|&y| v.hit(y).is_none()).collect();
    assert_eq!(gaps, [1, 13], "{}", plain(&rows));
    let mut v = TranscriptView::new(fixtures::pi());
    let rows = v.layout(80).to_vec();
    let gaps: Vec<usize> = (0..rows.len()).filter(|&y| v.hit(y).is_none()).collect();
    assert_eq!(gaps, [1, 3, 5, 7, 9, 13], "{}", plain(&rows));
    assert!(gaps.iter().all(|&y| rows[y].width() == 0));
}

#[test]
fn thinking_is_a_one_row_expandable_tool_style_row() {
    let mut v = TranscriptView::new(fixtures::pi());
    let rows = plain(v.layout(60))
        .lines()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    assert_eq!(
        rows[2],
        "  The user mentions an off-by-one. I should read the file f…"
    );
    assert_eq!(rows[4], "Let me look at the file first.");
    assert_eq!(v.hit(2), Some(Hit::Tool(2)));
    v.focus_step(true, 30);
    assert_eq!(v.focused, Some(2));
    v.toggle_focused();
    let rows = plain(v.layout(60));
    assert!(
        rows.contains("\n    The user mentions an off-by-one."),
        "{rows}"
    );
    assert!(
        rows.contains("\n    first, then edit the loop bound."),
        "{rows}"
    );
    // The body replaces the one-row gist, so the opening shows once.
    assert_eq!(rows.matches("The user mentions").count(), 1, "{rows}");
    assert_eq!(v.hit(2), Some(Hit::Tool(2)));
    assert!(v.click(2));
    assert!(!v.expanded.contains(&2));
}

#[test]
fn thinking_collapsed_preserves_inline_styles_truncation_and_zero_width() {
    let text = "**Plan** and `code`.\n\nNext.";
    let style = crate::theme::THINKING;
    let expected = Line::from(
        "Plan and code."
            .chars()
            .enumerate()
            .map(|(index, ch)| {
                Span::styled(
                    ch.to_string(),
                    if index < 4 {
                        style.add_modifier(Modifier::BOLD)
                    } else {
                        style
                    },
                )
            })
            .collect::<Vec<_>>(),
    )
    .style(style);
    assert_eq!(crate::tool::thinking_lines(text, 80, false), vec![expected]);
    {
        let rows = crate::tool::thinking_lines(text, 4, false);
        assert_eq!(plain(&rows), "Pla…");
        assert_eq!(rows[0].style.fg, Some(Color::Indexed(248)));
        assert!(
            rows[0]
                .style
                .add_modifier
                .contains(Modifier::DIM | Modifier::ITALIC)
        );
        assert!(!rows[0].style.add_modifier.contains(Modifier::REVERSED));
        physical(&rows, 4);
    }
    for expanded in [false, true] {
        assert!(crate::tool::thinking_lines(text, 0, expanded).is_empty());
    }
}

#[test]
fn thinking_expanded_preserves_body_indentation_and_styles() {
    let text = "**Plan** and `code`.\n\nNext.";
    let rows = crate::tool::thinking_lines(text, 80, true);
    assert_eq!(plain(&rows), "  Plan and code.\n  \n  Next.");
    for row in &rows {
        assert_eq!(row.spans[0], Span::raw("  "));
        assert_eq!(row.style, crate::theme::THINKING);
        for span in &row.spans[1..] {
            assert_eq!(span.style.fg, Some(Color::Indexed(248)));
            assert!(
                span.style
                    .add_modifier
                    .contains(Modifier::DIM | Modifier::ITALIC)
            );
        }
    }
    let bold: String = rows[0]
        .spans
        .iter()
        .filter(|span| span.style.add_modifier.contains(Modifier::BOLD))
        .map(|span| span.content.as_ref())
        .collect();
    assert_eq!(bold, "Plan");
    for (width, expected) in [(1, "a\nb"), (2, " a\n b"), (3, "  a\n  b"), (4, "  ab")] {
        let rows = crate::tool::thinking_lines("ab", width, true);
        assert_eq!(plain(&rows), expected);
        physical(&rows, width);
        for row in &rows {
            assert_eq!(row.spans[0], Span::raw(" ".repeat((width - 1).min(2))));
            assert!(!row.style.add_modifier.contains(Modifier::REVERSED));
        }
    }
}

#[test]
fn thinking_expanded_without_markdown_rows_falls_back_to_the_styled_gist() {
    for text in ["", " \n\t\n", "[guide]: https://example.invalid\n"] {
        for width in [1usize, 2, 3, 80] {
            let body_width = width - (width - 1).min(2);
            assert!(markdown(text, body_width).is_empty(), "{text:?}");
            let expected = Line::from(Vec::<Span<'static>>::new()).style(crate::theme::THINKING);
            for expanded in [false, true] {
                assert_eq!(
                    crate::tool::thinking_lines(text, width, expanded),
                    vec![expected.clone()],
                    "{text:?}, width {width}, expanded {expanded}"
                );
            }
        }
    }
}

/// The palette follows the terminal: no RGB colour anywhere and no background at all, so
/// text keeps the terminal's own background on light and dark themes.
#[test]
fn rendered_rows_use_terminal_palette_colours_and_no_backgrounds() {
    for make in [fixtures::pi, fixtures::claude, fixtures::dense] {
        let mut v = TranscriptView::new(make());
        v.expanded = v.items.iter().map(|i| i.id).collect();
        v.focused = Some(2);
        for row in v.layout(100) {
            for style in std::iter::once(row.style).chain(row.spans.iter().map(|s| s.style)) {
                assert!(style.bg.is_none(), "background in {row:?}");
                assert!(!matches!(style.fg, Some(Color::Rgb(..))), "RGB in {row:?}");
            }
        }
    }
    let code = crate::highlight::highlight("fn main() { let x = \"s\"; } // c\n", "rs");
    let foregrounds: Vec<_> = code.iter().flatten().filter_map(|s| s.style.fg).collect();
    assert!(
        foregrounds.iter().any(|color| matches!(
            color,
            Color::Black
                | Color::Red
                | Color::Green
                | Color::Yellow
                | Color::Blue
                | Color::Magenta
                | Color::Cyan
                | Color::Gray
                | Color::Indexed(_)
        )),
        "expected ANSI palette colors, got {foregrounds:?}"
    );
    assert!(
        foregrounds
            .iter()
            .all(|color| !matches!(color, Color::Rgb(..))),
        "RGB foregrounds: {foregrounds:?}"
    );
}
