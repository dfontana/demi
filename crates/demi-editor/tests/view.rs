use demi_editor::layout::{render_body, rows, wrap_line};
use demi_editor::widget::EditorView;
use demi_editor::{Editor, EditorStyles, Key, KeyCode, Mode, Outcome};
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

fn key(editor: &mut Editor, code: KeyCode) {
    let _ = editor.handle_key(Key::new(code));
}

fn chars(editor: &mut Editor, text: &str) {
    for ch in text.chars() {
        let _ = editor.handle_key(Key::char(ch));
    }
}

fn normal_at(editor: &mut Editor, column: usize) {
    key(editor, KeyCode::Esc);
    chars(editor, "gh");
    for _ in 0..column {
        chars(editor, "l");
    }
}

fn editor_styles(border: Color) -> EditorStyles {
    EditorStyles {
        border: Style::new().fg(border),
        insert_mode: Style::new().add_modifier(Modifier::DIM),
        normal_mode: Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD),
        select_mode: Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD),
        selection: Style::new().add_modifier(Modifier::REVERSED),
        jump_label: Style::new().fg(Color::Red).add_modifier(Modifier::BOLD),
        cursor: Style::new()
            .fg(Color::Black)
            .bg(Color::Cyan)
            .add_modifier(Modifier::BOLD),
    }
}

fn render(editor: &Editor, area: Rect) -> (Buffer, Option<Position>) {
    let mut buffer = Buffer::empty(area);
    let cursor = EditorView {
        editor,
        styles: editor_styles(Color::Blue),
    }
    .render_with_cursor(area, &mut buffer);
    (buffer, cursor)
}

fn assert_layout_widget_parity(editor: &Editor, content_width: usize) {
    let visual_rows = rows(editor, content_width);
    let expected = render_body(editor, content_width + 1);
    assert_eq!(expected.len(), visual_rows.len());

    // Two borders plus the widget's reserved cursor column.
    let area = Rect::new(
        3,
        5,
        (content_width + 3) as u16,
        (visual_rows.len() + 2) as u16,
    );
    let (buffer, _) = render(editor, area);
    for (row_index, line) in expected.iter().enumerate() {
        let y = area.y + 1 + row_index as u16;
        let mut x = area.x + 1;
        for grapheme in line.graphemes(true) {
            assert_eq!(
                buffer[(x, y)].symbol(),
                grapheme,
                "layout/widget mismatch at row {row_index}, column {} for {line:?}",
                x - area.x - 1
            );
            x += grapheme.width().max(1) as u16;
        }
    }
}

#[test]
fn trailing_terminator_does_not_add_a_visual_row() {
    let editor = Editor::new("plain");
    let visual_rows = rows(&editor, 40);
    assert_eq!(visual_rows.len(), 1);
    assert_eq!(visual_rows[0].text, "plain");
    assert_eq!(render_body(&editor, 40), ["plain"]);
    assert_eq!(
        EditorView {
            editor: &editor,
            styles: editor_styles(Color::Blue),
        }
        .desired_height(40, 10),
        3
    );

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

    assert_eq!(
        wrap_line("alpha beta gamma delta epsilon zeta", 31),
        [(0, 31), (31, 35)]
    );
    let combined = "e\u{301}x";
    let ranges = wrap_line(combined, 1);
    assert_eq!(
        ranges,
        [(0, "e\u{301}".len()), ("e\u{301}".len(), combined.len())]
    );

    let wrapped = Editor::new("alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu");
    assert_eq!(
        render_body(&wrapped, 32),
        [
            "alpha beta gamma delta epsilon",
            "zeta eta theta iota kappa",
            "lambda mu"
        ]
    );
    let hard_wrapped = Editor::new("alpha beta boundarywordxyz omega theta iota kappa");
    assert_eq!(
        render_body(&hard_wrapped, 32),
        ["alpha beta boundarywordxyz", "omega theta iota kappa"]
    );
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
fn layout_and_widget_render_graphemes_identically_across_soft_wraps_and_labels() {
    let family = "👩‍👩‍👧‍👦";
    let text = format!("\u{301}a\t界{family}Z");
    let editor = Editor::new(&text);
    let visual_rows = rows(&editor, 8);
    assert_eq!(
        visual_rows
            .iter()
            .map(|row| (row.doc_start, row.visual_start))
            .collect::<Vec<_>>(),
        [(0, 0), ("\u{301}a\t".chars().count(), 4)]
    );
    assert_eq!(
        render_body(&editor, 9),
        ["◌\u{301}a".to_owned(), format!("界{family}Z")]
    );
    assert_layout_widget_parity(&editor, 8);

    // The first label replaces a wide grapheme but occupies its two cells;
    // the second label still maps to the next logical character.
    let mut labelled = Editor::new("base 界x tail");
    key(&mut labelled, KeyCode::Esc);
    chars(&mut labelled, "gggw");
    let target = "base ".chars().count();
    let (labels, prefix) = labelled.labels().expect("jump labels are active");
    assert_eq!(prefix, None);
    let (label, offset) = labels
        .iter()
        .find(|(_, offset)| *offset == target)
        .expect("the wide second word is a jump target");
    assert_eq!(*offset, target);
    let label = label.chars().collect::<Vec<_>>();
    let area = Rect::new(3, 5, 23, 4);
    let (buffer, _) = render(&labelled, area);
    let label_x = area.x + 1 + "base ".chars().count() as u16;
    let label_y = area.y + 1;
    assert_eq!(buffer[(label_x, label_y)].symbol(), label[0].to_string());
    assert_eq!(buffer[(label_x + 1, label_y)].symbol(), " ");
    assert_eq!(
        buffer[(label_x + 2, label_y)].symbol(),
        label[1].to_string()
    );
    assert_eq!(buffer[(label_x, label_y)].style().fg, Some(Color::Red));
    assert_eq!(buffer[(label_x + 2, label_y)].style().fg, Some(Color::Red));
    assert_layout_widget_parity(&labelled, 20);
}

#[test]
fn tab_expansion_uses_the_shared_width_for_layout_and_rendering() {
    let editor = Editor::new("a\tb");
    let visual_rows = rows(&editor, 5);
    assert_eq!(visual_rows.len(), 1);
    assert_eq!(visual_rows[0].text, "a\tb");

    let (buffer, cursor) = render(&editor, Rect::new(0, 0, 8, 4));
    let y = 1;
    assert_eq!(buffer[(1, y)].symbol(), "a");
    for x in 2..=4 {
        assert_eq!(buffer[(x, y)].symbol(), " ");
    }
    assert_eq!(buffer[(5, y)].symbol(), "b");
    assert_eq!(cursor, Some(Position::new(6, y)));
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
    assert_eq!(render_body(&editor, 5), ["abcd", "e", "X"]);
    assert_layout_widget_parity(&editor, 4);

    let area = Rect::new(0, 0, 7, 5);
    let (buffer, cursor) = render(&editor, area);
    assert_eq!(buffer[(1, 2)].symbol(), "e");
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
    assert_eq!(render_body(&narrow, 3), ["ab", "c", "X"]);
    assert_layout_widget_parity(&narrow, 2);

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

    assert_eq!(
        EditorView {
            editor: &editor,
            styles: editor_styles(Color::Blue),
        }
        .desired_height(0, 0),
        3
    );
}

#[test]
fn content_width_and_height_account_for_borders_and_the_cursor_column() {
    for (width, expected) in [
        (0, 0),
        (1, 0),
        (2, 0),
        (3, 0),
        (4, 1),
        (7, 4),
        (u16::MAX, 65_532),
    ] {
        assert_eq!(EditorView::content_width(width), expected);
    }

    let editor = Editor::new("abcd");
    let view = EditorView {
        editor: &editor,
        styles: editor_styles(Color::Blue),
    };
    for (width, expected) in [(0, 6), (3, 6), (4, 6), (5, 4), (6, 4), (7, 3)] {
        assert_eq!(view.desired_height(width, 10), expected, "width {width}");
        assert_eq!(view.desired_height(width, 0), 3);
    }
}

#[test]
fn regex_prompt_keeps_its_border_label_and_consumes_accept_or_cancel() {
    for finish in [KeyCode::Enter, KeyCode::Esc] {
        let mut editor = Editor::new("a1 b22 c333");
        key(&mut editor, KeyCode::Esc);
        chars(&mut editor, "%");
        let original = editor.selection();
        chars(&mut editor, "s[0-9]+");
        let area = Rect::new(3, 4, 40, 5);
        let (buffer, _) = render(&editor, area);
        let bottom: String = (area.x..area.right())
            .map(|x| buffer[(x, area.bottom() - 1)].symbol())
            .collect();
        assert!(bottom.contains(" s/ [0-9]+█ "), "{bottom}");
        assert_eq!(editor.selection().len(), 3, "live preview");

        assert_eq!(editor.handle_key(Key::new(finish)), Outcome::Handled);
        let (buffer, _) = render(&editor, area);
        let bottom: String = (area.x..area.right())
            .map(|x| buffer[(x, area.bottom() - 1)].symbol())
            .collect();
        assert!(bottom.contains(" NORMAL "), "{bottom}");
        assert!(!bottom.contains(" s/ "), "{bottom}");
        if finish == KeyCode::Esc {
            assert_eq!(editor.selection(), original);
        } else {
            assert_eq!(editor.selection().len(), 3);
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
    // The widget's area is seven columns: two borders and the reserved cursor
    // column leave the same four text columns used by navigation.
    editor.set_viewport_width(EditorView::content_width(7));
    key(&mut editor, KeyCode::Up);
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
    key(&mut editor, KeyCode::Left);
    key(&mut editor, KeyCode::Left);
    key(&mut editor, KeyCode::Left);
    assert_eq!(editor.cursor_offset(), 2);

    let area = Rect::new(0, 0, 12, 5);
    let (_, cursor) = render(&editor, area);
    assert_eq!(cursor, Some(Position::new(3, 1)));

    key(&mut editor, KeyCode::Left);
    assert_eq!(editor.cursor_offset(), 1);
    key(&mut editor, KeyCode::Right);
    key(&mut editor, KeyCode::Right);
    assert_eq!(editor.cursor_offset(), 3);
    let (_, cursor) = render(&editor, area);
    assert_eq!(cursor, Some(Position::new(1, 2)));
}

#[test]
fn normal_mode_multigrapheme_selection_is_highlighted() {
    let mut editor = Editor::new("abcd");
    normal_at(&mut editor, 0);
    chars(&mut editor, "vll");
    key(&mut editor, KeyCode::Esc);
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
        key(&mut editor, KeyCode::Esc);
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
        key(&mut editor, KeyCode::Esc);
        chars(&mut editor, "ggC");
        chars(&mut editor, suffix);
        assert_eq!(editor.mode(), mode);
        assert_eq!(editor.selection().len(), 2);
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
            key(&mut editor, KeyCode::Esc);
            chars(&mut editor, setup);
            chars(&mut editor, suffix);
            assert_eq!(editor.selection().len(), 2);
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
        key(&mut editor, KeyCode::Esc);
        chars(&mut editor, r"%s\r\n");
        key(&mut editor, KeyCode::Enter);
        chars(&mut editor, suffix);
        assert_eq!(editor.selection().len(), 2);
        assert_eq!(editor.primary_selection_index(), 0);
        let secondary = editor.selection()[1];
        assert_eq!(secondary.cursor, editor.text().chars().count());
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
    key(&mut editor, KeyCode::Esc);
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
