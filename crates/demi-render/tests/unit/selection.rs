use super::*;
use crate::TranscriptView;
use crate::model::{Item, ItemBody, Tool, ToolKind, ToolOut, ToolStatus};
use crate::wrap::wrap_rows_indent;
use ratatui::text::Span;

fn copies(rows: Vec<Row>) -> Vec<CopyRow> {
    rows.into_iter().map(|row| row.copy).collect()
}
fn all(rows: &[CopyRow]) -> String {
    selected_text(rows, (0, 0), (rows.len().saturating_sub(1), usize::MAX))
}

#[test]
fn soft_wraps_keep_source_spaces_but_not_visual_padding_or_newlines() {
    for width in 1..30 {
        for text in [
            "alpha beta   gamma delta",
            "- abcdefghijklmnop qrst uv",
            "  indented text with long words",
            "abc   ",
        ] {
            let rows = copies(wrap_rows_indent(Line::from(text), width, None));
            assert_eq!(all(&rows), text, "width={width}");
            assert_eq!(
                selected_text(&rows, (rows.len() - 1, usize::MAX), (0, 0)),
                text
            );
        }
    }
}

#[test]
fn tabs_are_one_source_character_even_when_their_display_cells_wrap() {
    for width in 1..20 {
        for text in ["\talpha\tbeta", "\t\tX", "- abc\tdef"] {
            let rows = copies(wrap_rows_indent(Line::from(text), width, Some(0)));
            assert_eq!(all(&rows), text, "width={width}");
        }
    }
    let rows = copies(wrap_rows_indent(Line::from("\tX"), 10, Some(0)));
    for column in 0..4 {
        assert_eq!(selected_text(&rows, (0, column), (0, column)), "\t");
    }
}

#[test]
fn true_newlines_and_blank_lines_survive_wrapping() {
    for width in 1..20 {
        let rows = copies(wrap_rows_indent(
            Line::from(Span::raw("abc def\n\n  ghi jkl\nlast")),
            width,
            Some(0),
        ));
        assert_eq!(all(&rows), "abc def\n\n  ghi jkl\nlast", "width={width}");
    }
}

#[test]
fn unicode_endpoints_snap_to_graphemes_even_across_style_spans() {
    let line = Line::from(vec![Span::raw("e"), Span::raw("\u{301}界👩‍💻Z")]);
    let rows = copies(wrap_rows_indent(line, 20, Some(0)));
    assert_eq!(selected_text(&rows, (0, 0), (0, 0)), "e\u{301}");
    assert_eq!(selected_text(&rows, (0, 2), (0, 1)), "界");
    assert_eq!(selected_text(&rows, (0, 4), (0, 3)), "👩‍💻");
    for width in 1..12 {
        let rows = copies(wrap_rows_indent(
            Line::from("界e\u{301}👩‍💻स्त्रीZ"),
            width,
            Some(0),
        ));
        assert_eq!(all(&rows), "界e\u{301}👩‍💻स्त्रीZ");
    }
    assert_eq!(
        selected_text(&rows, (usize::MAX, 0), (usize::MAX, usize::MAX)),
        ""
    );
    assert_eq!(selected_text(&[], (0, 0), (0, 1)), "");
    assert!(wrap_rows_indent(Line::from("界"), 0, None).is_empty());
}

#[test]
fn markdown_copy_preserves_parser_newlines_without_changing_display_wraps() {
    for width in [12, 20, 80] {
        let rows = crate::markdown::markdown_gfx(
            "**first** line\nsecond line\n\nthird paragraph",
            width,
            None,
        );
        let rows = copies(rows);
        assert_eq!(all(&rows), "first line\nsecond line\n\nthird paragraph");
    }
    // Soft breaks in source containers must not turn their markers into literal text.
    let rows = crate::markdown::markdown_gfx("> first\n> second\n\n- alpha\n  beta", 80, None);
    let display: String = rows
        .iter()
        .flat_map(|row| &row.line.spans)
        .map(|s| s.content.as_ref())
        .collect();
    assert!(
        !display
            .chars()
            .any(|c| ('\u{e000}'..='\u{f8ff}').contains(&c))
    );
    assert!(all(&copies(rows)).contains("first\nsecond"));
}

#[test]
fn review_soft_break_copy_does_not_change_markdown_delimiter_flanking_or_entities() {
    use ratatui::style::Modifier;
    let rows = crate::markdown::markdown_gfx("_one_\ntwo", 80, None);
    assert!(
        rows[0]
            .line
            .spans
            .iter()
            .take(3)
            .all(|s| s.style.add_modifier.contains(Modifier::ITALIC))
    );
    assert_eq!(all(&copies(rows)), "one\ntwo");
    let rows = crate::markdown::markdown_gfx("&#xE000; before\nnext", 80, None);
    assert_eq!(all(&copies(rows)), "\u{e000} before\nnext");
    let rows = crate::markdown::markdown_gfx("first\n\u{301}second", 80, None);
    assert_eq!(all(&copies(rows)), "first\n\u{301}second");
}

#[test]
fn review_table_cell_copy_is_independent_of_visual_width() {
    let source = "| head |\n| --- |\n| alpha beta gamma delta |";
    for width in [12, 16, 24, 80] {
        let rows = crate::markdown::markdown_gfx(source, width, None);
        let plain: Vec<String> = rows
            .iter()
            .map(|row| row.line.spans.iter().map(|s| s.content.as_ref()).collect())
            .collect();
        let start_y = plain.iter().position(|s| s.contains("alpha")).unwrap();
        let end_y = plain.iter().rposition(|s| s.contains("delta")).unwrap();
        let a = (
            start_y,
            plain[start_y][..plain[start_y].find("alpha").unwrap()].width(),
        );
        let b = (
            end_y,
            plain[end_y][..plain[end_y].find("delta").unwrap()].width() + 4,
        );
        let rows = copies(rows);
        assert_eq!(
            selected_text(&rows, a, b),
            "alpha beta gamma delta",
            "width={width}"
        );
        assert_eq!(
            selected_text(&rows, b, a),
            "alpha beta gamma delta",
            "reverse width={width}"
        );
    }
}

#[test]
fn review_multicolumn_tables_copy_logical_cells_and_only_visible_fragments() {
    let source =
        "| h1 | h2 |\n| --- | --- |\n| alpha   beta gamma | 界e\u{301}🙂 tail |\n| final | xx |";
    for width in [1, 2, 5, 8, 12, 16, 24, 80] {
        let rows = copies(crate::markdown::markdown_gfx(source, width, None));
        assert_eq!(
            all(&rows),
            "h1\th2\nalpha   beta gamma\t界e\u{301}🙂 tail\nfinal\txx",
            "width={width}"
        );
        let table = rows[0].table.as_ref().unwrap();
        let cell = table
            .cells
            .iter()
            .find(|cell| cell.row == 1 && cell.column == 0)
            .unwrap();
        let positions: Vec<_> = rows
            .iter()
            .enumerate()
            .flat_map(|(y, row)| {
                row.cells
                    .iter()
                    .filter(|glyph| {
                        glyph.bytes.start >= cell.bytes.start && glyph.bytes.end <= cell.bytes.end
                    })
                    .map(move |glyph| (y, glyph.columns.start))
            })
            .collect();
        assert_eq!(
            selected_text(&rows, positions[0], *positions.last().unwrap()),
            "alpha   beta gamma",
            "cell width={width}"
        );
    }
    let rows = copies(crate::markdown::markdown_gfx(
        "| head |\n| --- |\n| alpha beta gamma delta |",
        12,
        None,
    ));
    let first = rows
        .iter()
        .position(|row| {
            row.cells.iter().any(|c| {
                let table = row.table.as_ref().unwrap();
                table
                    .cells
                    .iter()
                    .any(|cell| cell.row == 1 && cell.bytes.contains(&c.bytes.start))
            })
        })
        .unwrap();
    assert_eq!(all(&rows[first..first + 1]), "alpha");
    assert_eq!(all(&rows[first..first + 2]), "alpha beta");
    assert!(!rows[first].contains(0));
    assert!(!rows[first].contains(1));
    assert!(rows[first].contains(2));
}

#[test]
fn review_table_tabs_keep_provenance_for_every_visible_fragment_at_widths_1_to_80() {
    let source = "| Header |\n|---|\n| a\tbc |";
    let logical = "a\tbc";
    for width in 1..=80 {
        let rendered = crate::markdown::markdown_gfx(source, width, None);
        let plain: Vec<String> = rendered
            .iter()
            .map(|row| row.line.spans.iter().map(|s| s.content.as_ref()).collect())
            .collect();
        let after_header = plain.iter().position(|line| line.contains('┤')).unwrap() + 1;
        let body_end = plain
            .iter()
            .enumerate()
            .skip(after_header)
            .find(|(_, line)| line.contains('└'))
            .unwrap()
            .0;
        let rows = copies(rendered);
        for (y, line) in plain.iter().enumerate().take(body_end).skip(after_header) {
            let mut column = 0;
            let mut visible = Vec::new();
            for glyph in line.graphemes(true) {
                if matches!(glyph, "a" | "b" | "c") {
                    let from = logical.find(glyph).unwrap();
                    let position = (y, column);
                    assert!(
                        rows[y].contains(column),
                        "missing {glyph} at width={width}, row={y}"
                    );
                    assert_eq!(
                        selected_text(&rows, position, position),
                        glyph,
                        "glyph width={width}"
                    );
                    visible.push((position, from));
                }
                column += glyph.width();
            }
            if let (Some(first), Some(last)) = (visible.first(), visible.last()) {
                let expected = &logical[first.1..last.1 + 1];
                assert_eq!(
                    selected_text(&rows, first.0, last.0),
                    expected,
                    "fragment width={width}, row={y}"
                );
                assert_eq!(
                    selected_text(&rows, last.0, first.0),
                    expected,
                    "reverse fragment width={width}, row={y}"
                );
            }
        }
        assert_eq!(all(&rows), "Header\na\tbc", "whole cell width={width}");
    }
}

#[test]
fn review_elided_table_tabs_preserve_unicode_source_offsets() {
    for width in 1..=80 {
        let rows = copies(crate::markdown::markdown_gfx(
            "| Header |\n|---|\n| e\t\u{301}🙂 |",
            width,
            None,
        ));
        assert_eq!(all(&rows), "Header\ne\t\u{301}🙂", "width={width}");
    }
}

#[test]
fn review_ambiguous_table_whitespace_keeps_combining_copy_and_highlight_at_widths_1_to_80() {
    let logical = "A  \u{301}Z";
    for width in 1..=80 {
        let rendered =
            crate::markdown::markdown_gfx("| Header |\n|---|\n| A  \u{301}Z |", width, None);
        let plain: Vec<String> = rendered
            .iter()
            .map(|row| row.line.spans.iter().map(|s| s.content.as_ref()).collect())
            .collect();
        let after_header = plain.iter().position(|line| line.contains('┤')).unwrap() + 1;
        let body_end = plain
            .iter()
            .enumerate()
            .skip(after_header)
            .find(|(_, line)| line.contains('└'))
            .unwrap()
            .0;
        let rows = copies(rendered);
        let mut positions = Vec::new();
        for (y, line) in plain.iter().enumerate().take(body_end).skip(after_header) {
            let mut column = 0;
            let mut visible = Vec::new();
            for glyph in line.graphemes(true) {
                let source = match glyph {
                    "A" => Some(0..1),
                    " \u{301}" => Some(2..5),
                    "Z" => Some(5..6),
                    _ => None,
                };
                if let Some(source) = source {
                    let position = (y, column);
                    assert!(
                        rows[y].contains(column),
                        "missing {glyph:?} width={width}, row={y}"
                    );
                    assert_eq!(
                        selected_text(&rows, position, position),
                        glyph,
                        "glyph width={width}"
                    );
                    assert!(
                        selected_cells(&rows, position, position)
                            .iter()
                            .any(|(row, cells)| *row == y && cells.contains(&column)),
                        "missing highlight width={width}, row={y}"
                    );
                    visible.push((position, source));
                    positions.push(position);
                }
                column += glyph.width();
            }
            if let (Some(first), Some(last)) = (visible.first(), visible.last()) {
                let expected = &logical[first.1.start..last.1.end];
                assert_eq!(
                    selected_text(&rows, first.0, last.0),
                    expected,
                    "fragment width={width}, row={y}"
                );
                assert_eq!(
                    selected_text(&rows, last.0, first.0),
                    expected,
                    "reverse fragment width={width}, row={y}"
                );
            }
        }
        assert_eq!(
            positions.len(),
            3,
            "all source graphemes are visible at width={width}"
        );
        let (a, b) = (positions[0], *positions.last().unwrap());
        assert_eq!(selected_text(&rows, a, b), logical, "forward width={width}");
        assert_eq!(selected_text(&rows, b, a), logical, "reverse width={width}");
        assert_eq!(
            selected_cells(&rows, a, b),
            selected_cells(&rows, b, a),
            "reverse highlight width={width}"
        );
        for position in positions {
            assert!(
                selected_cells(&rows, a, b)
                    .iter()
                    .any(|(y, cells)| *y == position.0 && cells.contains(&position.1)),
                "whole-cell highlight width={width}"
            );
        }
        assert_eq!(
            all(&rows),
            "Header\nA  \u{301}Z",
            "whole table width={width}"
        );
    }
}

#[test]
fn code_and_tool_text_keep_newlines_and_skip_block_and_diff_gutters() {
    let mut view = TranscriptView::new(vec![Item {
        id: 1,
        rev: 0,
        body: ItemBody::Tool(Tool {
            name: "bash".into(),
            kind: ToolKind::Execute,
            params: "cmd".into(),
            status: ToolStatus::Done,
            summary: None,
            output: vec![ToolOut::Terminal {
                text: "long line of output\n\nnext".into(),
                exit_code: None,
            }],
        }),
    }]);
    view.expanded.insert(1);
    view.layout(14);
    let rows = view.visible_copy_rows(100);
    assert_eq!(all(&rows[1..]), "long line of output\n\nnext");
    assert!(
        rows[1..]
            .iter()
            .flat_map(|row| &row.cells)
            .all(|cell| cell.columns.start >= 4)
    );
    let rows = copies(crate::diff::diff_rows(
        "file.txt",
        None,
        "abcdefghijk\nnext\n",
        10,
    ));
    assert_eq!(all(&rows), "abcdefghijk\nnext");
    let rows = copies(crate::markdown::code_rows(
        "  abcdefghij\n\nnext",
        "text",
        5,
    ));
    assert_eq!(all(&rows), "  abcdefghij\n\nnext");
}

#[test]
fn capped_tool_notices_copy_only_their_visible_truncated_text() {
    let tool = Tool {
        name: "bash".into(),
        kind: ToolKind::Execute,
        params: String::new(),
        status: ToolStatus::Done,
        summary: None,
        output: vec![ToolOut::Text("x".repeat(500))],
    };
    let rows = crate::tool::body_gfx(&tool, 8, None);
    let note = rows.last().unwrap();
    let visible: String = note.line.spans.iter().map(|s| s.content.as_ref()).collect();
    assert_eq!(note.copy.text, visible.trim_start());
    assert!(!note.copy.text.contains("attach for full output"));
    assert!(
        rows[rows.len() - 2].copy.newline,
        "a cap notice is not a soft wrap of source text"
    );
}

#[test]
fn generated_indentation_and_images_have_no_selectable_cells() {
    let mut row = Row::from(Line::from("界abc"));
    row.indent(4);
    assert!(!row.copy.contains(3));
    assert!(row.copy.contains(4));
    assert!(row.copy.contains(5));
    assert_eq!(all(&[row.copy]), "界abc");
    assert!(Row::image(Line::from("placeholder")).copy.cells.is_empty());
}
