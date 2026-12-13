use super::support::{chars, key};
use crate::editor::layout::rows;
use crate::editor::view;
use crate::editor::{Editor, Mode, Outcome};
use crossterm::event::KeyCode;
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

fn press_key(editor: &mut Editor, code: KeyCode) {
    let _ = editor.handle_key(key(code));
}

fn normal_at(editor: &mut Editor, column: usize) {
    press_key(editor, KeyCode::Esc);
    chars(editor, "gh");
    for _ in 0..column {
        chars(editor, "l");
    }
}

fn render(editor: &Editor, area: Rect) -> (Buffer, Option<Position>) {
    let mut buffer = Buffer::empty(area);
    let cursor = view::draw(editor, area, &mut buffer, Style::new().fg(Color::Blue));
    (buffer, cursor)
}

fn body_line(buffer: &Buffer, area: Rect, row: u16) -> String {
    (area.x + 1..area.right().saturating_sub(2))
        .map(|x| buffer[(x, row)].symbol())
        .collect::<String>()
        .trim_end()
        .to_owned()
}

#[test]
fn trailing_terminator_does_not_add_a_visual_row() {
    let editor = Editor::new("plain");
    let visual_rows = rows(&editor, 40);
    assert_eq!(visual_rows.len(), 1);
    assert_eq!(visual_rows[0].text, "plain");
    assert_eq!(view::composer_desired_height(&editor, 40, 10), 2);
    let area = Rect::new(0, 0, 43, 3);
    let (buffer, _) = render(&editor, area);
    assert_eq!(body_line(&buffer, area, 1), "plain");

    let multiline = Editor::new("first\nsecond");
    let visual_rows = rows(&multiline, 40);
    assert_eq!(
        visual_rows.iter().map(|row| row.line).collect::<Vec<_>>(),
        [0, 1]
    );
    assert_eq!(
        visual_rows
            .iter()
            .map(|row| row.text.as_str())
            .collect::<Vec<_>>(),
        ["first", "second"]
    );

    let explicit_blank_line = Editor::new("first\n");
    assert_eq!(rows(&explicit_blank_line, 40).len(), 2);
    assert_eq!(rows(&explicit_blank_line, 40)[1].text, "");

    let short_wrapped = Editor::new("alpha beta gamma delta epsilon zeta");
    assert_eq!(
        rows(&short_wrapped, 31)
            .iter()
            .map(|row| row.text.as_str())
            .collect::<Vec<_>>(),
        ["alpha beta gamma delta epsilon ", "zeta"]
    );
    let combined = rows(&Editor::new("e\u{301}x"), 1);
    assert_eq!(
        combined
            .iter()
            .map(|row| (row.doc_start, row.text.as_str()))
            .collect::<Vec<_>>(),
        [(0, "e\u{301}"), (2, "x")]
    );

    let wrapped = Editor::new("alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu");
    assert_eq!(
        rows(&wrapped, 31)
            .iter()
            .map(|row| row.text.as_str())
            .collect::<Vec<_>>(),
        [
            "alpha beta gamma delta epsilon ",
            "zeta eta theta iota kappa ",
            "lambda mu"
        ]
    );
    let hard_wrapped = Editor::new("alpha beta boundarywordxyz omega theta iota kappa");
    assert_eq!(
        rows(&hard_wrapped, 31)
            .iter()
            .map(|row| row.text.as_str())
            .collect::<Vec<_>>(),
        ["alpha beta boundarywordxyz ", "omega theta iota kappa"]
    );
}

#[test]
fn wrapped_spans_preserve_grapheme_and_crlf_offsets() {
    let editor = Editor::new("\u{301}界\t👩‍👩‍👧‍👦 e\u{301}\r\n\r\nw  xyz\r\n");
    assert_eq!(
        rows(&editor, 5)
            .iter()
            .map(|row| (row.line, row.doc_start, row.visual_start, row.text.as_str()))
            .collect::<Vec<_>>(),
        [
            (0, 0, 0, "\u{301}界\t"),
            (0, 3, 4, "👩‍👩‍👧‍👦 e\u{301}"),
            (1, 15, 0, ""),
            (2, 17, 0, "w  "),
            (2, 20, 3, "xyz"),
            (3, 25, 0, ""),
        ]
    );
    for (cap, height) in [(0, 2), (1, 2), (3, 4), (5, 6), (6, 7), (u16::MAX, 7)] {
        assert_eq!(view::composer_desired_height(&editor, 6, cap), height);
    }

    let narrow = Editor::new("界\t👩‍👩‍👧‍👦e\u{301}");
    for width in [0, 1] {
        assert_eq!(
            rows(&narrow, width)
                .iter()
                .map(|row| (row.doc_start, row.visual_start, row.text.as_str()))
                .collect::<Vec<_>>(),
            [(0, 0, "界"), (1, 2, "\t"), (2, 4, "👩‍👩‍👧‍👦"), (9, 6, "e\u{301}")]
        );
    }
}

#[test]
fn renders_combining_zwj_wide_and_tab_graphemes_without_splitting() {
    let editor = Editor::new("e\u{301}👩‍👩‍👧‍👦界\tX");
    let area = Rect::new(0, 0, 16, 4);
    let (buffer, cursor) = render(&editor, area);
    let y = 1;

    assert_eq!(buffer[(1, y)].symbol(), "e\u{301}");
    assert_eq!(buffer[(2, y)].symbol(), "👩‍👩‍👧‍👦");
    assert_eq!(buffer[(4, y)].symbol(), "界");
    assert_eq!(buffer[(6, y)].symbol(), " ");
    assert_eq!(buffer[(7, y)].symbol(), " ");
    assert_eq!(buffer[(8, y)].symbol(), " ");
    assert_eq!(buffer[(9, y)].symbol(), "X");
    assert_eq!(cursor, Some(Position::new(10, y)));

    let graphemes = "e\u{301}👩‍👩‍👧‍👦界".graphemes(true).collect::<Vec<_>>();
    assert_eq!(graphemes, ["e\u{301}", "👩‍👩‍👧‍👦", "界"]);
    assert_eq!(graphemes[1].width(), 2);
    assert_eq!(graphemes[2].width(), 2);
}

#[test]
fn wrapped_rows_keep_character_offsets_and_tab_stops_from_the_logical_column() {
    let editor = Editor::new("abcde\tX");
    let visual_rows = rows(&editor, 4);
    assert_eq!(
        visual_rows
            .iter()
            .map(|row| (row.text.as_str(), row.doc_start, row.visual_start))
            .collect::<Vec<_>>(),
        [("abcd", 0, 0), ("e\t", 4, 4), ("X", 6, 8)]
    );
    let area = Rect::new(0, 0, 7, 5);
    let (buffer, cursor) = render(&editor, area);
    assert_eq!(body_line(&buffer, area, 1), "abcd");
    assert_eq!(body_line(&buffer, area, 2), "e");
    assert_eq!(body_line(&buffer, area, 3), "X");
    for x in 2..=4 {
        assert_eq!(buffer[(x, 2)].symbol(), " ", "tab cell at x={x}");
    }
    assert_eq!(buffer[(1, 3)].symbol(), "X");
    assert_eq!(cursor, Some(Position::new(2, 3)));

    // At content width two, the tab on the second wrapped row begins at
    // logical column three: it occupies one cell, not three row-local cells.
    let mut narrow = Editor::new("abc\tX");
    let narrow_rows = rows(&narrow, 2);
    assert_eq!(
        narrow_rows
            .iter()
            .map(|row| (row.text.as_str(), row.doc_start, row.visual_start))
            .collect::<Vec<_>>(),
        [("ab", 0, 0), ("c\t", 2, 2), ("X", 4, 4)]
    );
    let area = Rect::new(0, 0, 5, 5);
    let (buffer, _) = render(&narrow, area);
    assert_eq!(body_line(&buffer, area, 1), "ab");
    assert_eq!(body_line(&buffer, area, 2), "c");
    assert_eq!(body_line(&buffer, area, 3), "X");

    normal_at(&mut narrow, 3);
    chars(&mut narrow, "vl");
    let (buffer, _) = render(&narrow, Rect::new(0, 0, 5, 5));
    assert_eq!(buffer[(2, 2)].symbol(), " ");
    let tab_style = buffer[(2, 2)].style();
    assert!(
        tab_style.add_modifier.contains(Modifier::REVERSED),
        "the single logical tab cell is selected and rendered"
    );
}

#[test]
fn tiny_and_zero_sized_rectangles_are_safe() {
    let editor = Editor::new("content");
    for (width, height) in [(0, 0), (0, 2), (1, 1), (1, 3), (2, 2), (3, 1), (3, 3)] {
        let area = Rect::new(5, 7, width, height);
        let (buffer, cursor) = render(&editor, area);
        if let Some(position) = cursor {
            assert!(position.x >= area.x && position.x < area.right());
            assert!(position.y >= area.y && position.y < area.bottom());
        }
        assert_eq!(buffer.area, area);
    }

    assert_eq!(view::composer_desired_height(&editor, 0, 0), 2);
}

#[test]
fn open_composer_width_and_height_reserve_only_the_cursor_and_top_rule() {
    for (width, expected) in [
        (0, 0),
        (1, 0),
        (2, 1),
        (3, 2),
        (4, 3),
        (7, 6),
        (u16::MAX, 65_534),
    ] {
        assert_eq!(view::composer_content_width(width), expected);
    }
    let editor = Editor::new("abcd");
    for (width, expected) in [(0, 5), (2, 5), (3, 3), (4, 3), (5, 2), (7, 2)] {
        assert_eq!(
            view::composer_desired_height(&editor, width, 10),
            expected,
            "width {width}"
        );
        assert_eq!(view::composer_desired_height(&editor, width, 0), 2);
    }
    let area = Rect::new(4, 7, 5, 2);
    let mut buffer = Buffer::empty(area);
    let cursor = view::draw_composer(&editor, area, &mut buffer, Style::new().fg(Color::Blue));
    assert_eq!(buffer[(4, 8)].symbol(), "a");
    assert_eq!(buffer[(7, 8)].symbol(), "d");
    assert_eq!(buffer[(8, 8)].symbol(), " ");
    assert_eq!(buffer[(4, 7)].symbol(), "─");
    assert_eq!(cursor, Some(Position::new(8, 8)));
}

#[test]
fn regex_prompt_keeps_its_border_label_and_consumes_accept_or_cancel() {
    for finish in [KeyCode::Enter, KeyCode::Esc] {
        let mut editor = Editor::new("a1 b22 c333");
        press_key(&mut editor, KeyCode::Esc);
        chars(&mut editor, "%");
        let original = editor.selection_snapshot();
        chars(&mut editor, "s[0-9]+");
        let area = Rect::new(3, 4, 40, 5);
        let (buffer, _) = render(&editor, area);
        let bottom: String = (area.x..area.right())
            .map(|x| buffer[(x, area.bottom() - 1)].symbol())
            .collect();
        assert!(bottom.contains(" s/ [0-9]+█ "), "{bottom}");
        assert_eq!(editor.selection_snapshot().len(), 3, "live preview");

        assert_eq!(editor.handle_key(key(finish)), Outcome::Handled);
        let (buffer, _) = render(&editor, area);
        let bottom: String = (area.x..area.right())
            .map(|x| buffer[(x, area.bottom() - 1)].symbol())
            .collect();
        assert!(bottom.contains(" NORMAL "), "{bottom}");
        assert!(!bottom.contains(" s/ "), "{bottom}");
        if finish == KeyCode::Esc {
            assert_eq!(editor.selection_snapshot(), original);
        } else {
            assert_eq!(editor.selection_snapshot().len(), 3);
        }
        assert_eq!(editor.text(), "a1 b22 c333");
    }
}

#[test]
fn offset_area_and_wrapped_cursor_positions_are_correct() {
    let mut editor = Editor::new("abcdef");
    let area = Rect::new(7, 11, 8, 5);

    // The inner width is six, with five content columns and one cursor cell.
    let (buffer, cursor) = render(&editor, area);
    assert_eq!(buffer[(8, 12)].symbol(), "a");
    assert_eq!(cursor, Some(Position::new(9, 13)));

    // A cursor exactly at the soft-wrap boundary belongs to the next row.
    normal_at(&mut editor, 5);
    let (_, cursor) = render(&editor, area);
    assert_eq!(cursor, Some(Position::new(8, 13)));
}

#[test]
fn vertical_scrolling_keeps_the_cursor_visible() {
    let editor = Editor::new("one\ntwo\nthree\nfour\nfive");
    let area = Rect::new(3, 4, 12, 4);
    let (buffer, cursor) = render(&editor, area);

    assert_eq!(buffer[(4, 6)].symbol(), "f");
    assert_eq!(cursor, Some(Position::new(8, 6)));
}

#[test]
fn vertical_navigation_and_rendered_cursor_share_the_viewport_width() {
    let mut editor = Editor::new("abcdefghij");
    // The editor's area is seven columns: two borders and the reserved cursor
    // column leave the same four text columns used by navigation.
    editor.set_viewport_width(view::content_width(7));
    press_key(&mut editor, KeyCode::Up);
    assert_eq!(editor.cursor_offset(), 6);

    let area = Rect::new(0, 0, 7, 5);
    let (buffer, cursor) = render(&editor, area);
    assert_eq!(buffer[(1, 1)].symbol(), "a");
    assert_eq!(buffer[(1, 2)].symbol(), "e");
    assert_eq!(cursor, Some(Position::new(3, 2)));
}

#[test]
fn cursor_on_a_newline_and_after_it_uses_the_expected_visual_line() {
    let mut editor = Editor::new("ab\ncd");
    press_key(&mut editor, KeyCode::Left);
    press_key(&mut editor, KeyCode::Left);
    press_key(&mut editor, KeyCode::Left);
    assert_eq!(editor.cursor_offset(), 2);

    let area = Rect::new(0, 0, 12, 5);
    let (_, cursor) = render(&editor, area);
    assert_eq!(cursor, Some(Position::new(3, 1)));

    press_key(&mut editor, KeyCode::Left);
    assert_eq!(editor.cursor_offset(), 1);
    press_key(&mut editor, KeyCode::Right);
    press_key(&mut editor, KeyCode::Right);
    assert_eq!(editor.cursor_offset(), 3);
    let (_, cursor) = render(&editor, area);
    assert_eq!(cursor, Some(Position::new(1, 2)));
}

#[test]
fn normal_mode_multigrapheme_selection_is_highlighted() {
    let mut editor = Editor::new("abcd");
    normal_at(&mut editor, 0);
    chars(&mut editor, "vll");
    press_key(&mut editor, KeyCode::Esc);
    assert_eq!(editor.mode(), Mode::Normal);

    let area = Rect::new(0, 0, 12, 4);
    let (buffer, _) = render(&editor, area);
    for x in [1, 2, 3, 4] {
        let style = buffer[(x, 1)].style();
        let has_reverse = style.add_modifier(Modifier::REVERSED) == style;
        assert_eq!(has_reverse, x < 4, "selection highlight at x={x}");
    }
}

#[test]
fn review_renders_all_visible_rows_below_the_primary_cursor() {
    for text in ["first\nsecond\nthird", "abcdefghijklmno"] {
        let mut editor = Editor::new(text);
        press_key(&mut editor, KeyCode::Esc);
        chars(&mut editor, "gg");
        let area = Rect::new(4, 6, 8, 6);
        let (buffer, cursor) = render(&editor, area);
        assert_eq!(cursor, Some(Position::new(5, 7)));
        for (row_index, row) in rows(&editor, 5).iter().enumerate() {
            for (column, ch) in row.text.chars().enumerate() {
                assert_eq!(
                    buffer[(5 + column as u16, 7 + row_index as u16)].symbol(),
                    ch.to_string(),
                    "row {row_index} of {text:?}"
                );
            }
        }
    }
}

#[test]
fn review_secondary_block_cursors_are_visible_in_every_mode() {
    for (suffix, mode, column) in [
        ("", Mode::Normal, 0),
        ("v", Mode::Select, 0),
        ("i", Mode::Insert, 0),
        ("a", Mode::Insert, 1),
    ] {
        let mut editor = Editor::new("ab\ncd");
        press_key(&mut editor, KeyCode::Esc);
        chars(&mut editor, "ggC");
        chars(&mut editor, suffix);
        assert_eq!(editor.mode(), mode);
        assert_eq!(editor.selection_snapshot().len(), 2);
        let (buffer, cursor) = render(&editor, Rect::new(0, 0, 12, 5));
        assert_eq!(cursor, Some(Position::new(1 + column, 2)));
        assert_eq!(buffer[(1 + column, 1)].bg, Color::Cyan, "{mode:?}/{suffix}");
        assert_eq!(buffer[(2 - column, 1)].bg, Color::Reset);
        if mode == Mode::Insert {
            chars(&mut editor, "X");
            assert_eq!(
                editor.text(),
                if column == 0 { "Xab\nXcd" } else { "aXb\ncXd" }
            );
        }
    }
}

#[test]
fn review_secondary_cursors_cover_wide_graphemes_and_virtual_line_end_cells() {
    for (text, setup, cursor_x, width) in [
        ("界b\n界d", "ggC", 1, 2),
        ("\tab\n\tcd", "ggC", 1, 4),
        ("ab\ncd", "gggllC", 3, 1),
        ("ab\r\ncd", "gggllC", 3, 1),
        ("\n", "ggC", 1, 1),
    ] {
        for suffix in ["", "v", "i"] {
            let mut editor = Editor::new(text);
            press_key(&mut editor, KeyCode::Esc);
            chars(&mut editor, setup);
            chars(&mut editor, suffix);
            assert_eq!(editor.selection_snapshot().len(), 2);
            let (buffer, cursor) = render(&editor, Rect::new(2, 3, 12, 5));
            assert_eq!(cursor, Some(Position::new(2 + cursor_x, 5)));
            for dx in 0..width {
                assert_eq!(
                    buffer[(2 + cursor_x + dx, 4)].bg,
                    Color::Cyan,
                    "{text:?}/{suffix}"
                );
            }
            assert_eq!(buffer[(2 + cursor_x + width, 4)].bg, Color::Reset);
        }
    }
}

#[test]
fn review_secondary_eof_cursor_below_the_primary_is_painted_in_all_modes() {
    for suffix in ["", "v", "i"] {
        let mut editor = Editor::new("ab\r\ncd");
        press_key(&mut editor, KeyCode::Esc);
        chars(&mut editor, r"%s\r\n");
        press_key(&mut editor, KeyCode::Enter);
        chars(&mut editor, suffix);
        assert_eq!(editor.selection_snapshot().len(), 2);
        assert_eq!(editor.sel.primary_index(), 0);
        let secondary = editor.selection_snapshot()[1];
        assert_eq!(secondary.2, editor.text().chars().count());
        let (buffer, cursor) = render(&editor, Rect::new(0, 0, 12, 5));
        assert_eq!(cursor, Some(Position::new(3, 1)));
        assert_eq!(buffer[(3, 2)].symbol(), " ");
        assert_eq!(buffer[(3, 2)].bg, Color::Cyan);
        if suffix == "i" {
            chars(&mut editor, "X");
            assert_eq!(editor.text(), "abX\r\ncdX");
        }
    }
}

#[test]
fn label_prefix_hides_nonmatching_gw_targets() {
    let text = (0..28)
        .map(|index| format!("word{index:02}"))
        .collect::<Vec<_>>()
        .join(" ");
    let mut editor = Editor::new(&text);
    press_key(&mut editor, KeyCode::Esc);
    chars(&mut editor, "gggw");
    chars(&mut editor, "b");

    let (labels, prefix) = editor.labels().expect("gw labels remain active");
    assert_eq!(prefix, Some('b'));
    let matching = labels
        .iter()
        .find(|(label, _)| label.starts_with('b'))
        .expect("at least one b-prefixed label");
    let area = Rect::new(0, 0, 256, 4);
    let (buffer, _) = render(&editor, area);
    let target_x = 1 + matching.1 as u16;
    assert_eq!(buffer[(target_x, 1)].symbol(), matching.0[..1].to_owned());
    assert_eq!(
        buffer[(target_x + 1, 1)].symbol(),
        matching.0[1..].to_owned()
    );
    assert_eq!(
        buffer[(1, 1)].symbol(),
        "w",
        "nonmatching aa labels stay hidden"
    );
    assert_eq!(buffer[(target_x, 1)].style().fg, Some(Color::Red));
}
