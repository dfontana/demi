//! Public-API gw journeys. Helix 25.07.1, not Pi's move-only/proximity order,
//! defines the candidates and selections; no private editor state is used.

use demi_editor::layout::render_body;
use demi_editor::widget::EditorView;
use demi_editor::{Editor, EditorStyles, Key, KeyCode, Mode, Outcome, SelectionRange, SubmitKind};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};

fn editor_styles() -> EditorStyles {
    EditorStyles {
        border: Style::new().fg(Color::Blue),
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

fn chars(editor: &mut Editor, text: &str) {
    for ch in text.chars() {
        assert_eq!(editor.handle_key(Key::char(ch)), Outcome::Handled);
    }
}

fn selection_text(editor: &Editor) -> Option<String> {
    (editor.mode() != Mode::Insert).then(|| {
        let ranges = editor.selection();
        let range = ranges[editor.primary_selection_index()];
        editor
            .text()
            .chars()
            .skip(range.from())
            .take(range.to() - range.from())
            .collect()
    })
}

fn freshly_typed(text: &str, mode: Mode) -> Editor {
    let mut editor = Editor::default();
    chars(&mut editor, text);
    assert_eq!(editor.mode(), Mode::Insert);
    assert_eq!(editor.cursor_offset(), text.chars().count());
    assert_eq!(editor.handle_key(Key::new(KeyCode::Esc)), Outcome::Handled);
    if mode == Mode::Select {
        chars(&mut editor, "v");
    }
    assert_eq!(editor.mode(), mode);
    editor
}

#[test]
fn fresh_eof_g_then_w_is_reachable_and_selects_the_whole_reverse_target() {
    for mode in [Mode::Normal, Mode::Select] {
        let mut editor = freshly_typed("the dog goes", mode);
        let before = editor.selection();
        chars(&mut editor, "g");
        assert!(editor.labels().is_none(), "g only arms the goto prefix");
        assert_eq!(editor.selection(), before);
        chars(&mut editor, "w");
        assert_eq!(
            editor.labels(),
            Some((
                vec![("aa".into(), 8), ("ab".into(), 4), ("ac".into(), 0)],
                None
            ))
        );
        assert_eq!(render_body(&editor, 32), ["ace abg aaes"]);
        chars(&mut editor, "a");
        assert_eq!(editor.labels().unwrap().1, Some('a'));
        assert_eq!(editor.selection(), before, "a prefix does not jump");
        chars(&mut editor, "a");
        assert!(editor.labels().is_none());
        assert_eq!(editor.mode(), mode);
        assert_eq!(selection_text(&editor).as_deref(), Some("goes"));
        assert_eq!(
            editor.selection(),
            [if mode == Mode::Normal {
                SelectionRange {
                    anchor: 8,
                    head: 12,
                    cursor: 11,
                }
            } else {
                SelectionRange {
                    anchor: 12,
                    head: 8,
                    cursor: 8,
                }
            }]
        );
        chars(&mut editor, "creplacement");
        assert_eq!(editor.text(), "the dog replacement");
        assert_eq!(
            editor.handle_key(Key::new(KeyCode::Enter)),
            Outcome::Submit(SubmitKind::Default)
        );
    }
}

#[test]
fn start_gw_skips_current_word_and_extends_select_through_the_whole_target() {
    for mode in [Mode::Normal, Mode::Select] {
        let mut editor = freshly_typed("the dog goes", Mode::Normal);
        chars(&mut editor, "gg");
        if mode == Mode::Select {
            chars(&mut editor, "v");
        }
        chars(&mut editor, "gw");
        assert_eq!(
            editor.labels(),
            Some((vec![("aa".into(), 4), ("ab".into(), 8)], None))
        );
        chars(&mut editor, "ab");
        assert_eq!(editor.mode(), mode);
        assert_eq!(editor.cursor_offset(), 11);
        assert_eq!(
            selection_text(&editor).as_deref(),
            Some(if mode == Mode::Normal {
                "goes"
            } else {
                "the dog goes"
            })
        );
        assert!(editor.labels().is_none());
    }
}

#[test]
fn middle_gw_alternates_forward_backward_and_keeps_helix_selection_direction() {
    for (mode, choice, selection, cursor) in [
        (Mode::Normal, "aa", "dd", 10),
        (Mode::Normal, "ab", "bb", 4),
        (Mode::Normal, "ac", "ee", 13),
        (Mode::Normal, "ad", "aa", 1),
        (Mode::Select, "aa", "cc dd", 10),
        (Mode::Select, "ab", "bb c", 3),
        (Mode::Select, "ac", "cc dd ee", 13),
        (Mode::Select, "ad", "aa bb c", 0),
    ] {
        let mut editor = freshly_typed("aa bb cc dd ee", Mode::Normal);
        chars(&mut editor, "ggllllll");
        if mode == Mode::Select {
            chars(&mut editor, "v");
        }
        chars(&mut editor, "gw");
        assert_eq!(
            editor.labels(),
            Some((
                vec![
                    ("aa".into(), 9),
                    ("ab".into(), 3),
                    ("ac".into(), 12),
                    ("ad".into(), 0)
                ],
                None
            ))
        );
        chars(&mut editor, choice);
        assert_eq!(editor.mode(), mode);
        assert_eq!(
            selection_text(&editor).as_deref(),
            Some(selection),
            "{mode:?}/{choice}"
        );
        assert_eq!(editor.cursor_offset(), cursor, "{mode:?}/{choice}");
    }
}

#[test]
fn one_grapheme_words_and_punctuation_have_no_labels() {
    let mut editor = freshly_typed("a dog ! bb x cc", Mode::Normal);
    chars(&mut editor, "gggw");
    assert_eq!(
        editor.labels(),
        Some((
            vec![("aa".into(), 2), ("ab".into(), 8), ("ac".into(), 13)],
            None
        ))
    );
    chars(&mut editor, "aa");
    assert_eq!(selection_text(&editor).as_deref(), Some("dog"));

    let mut editor = freshly_typed("a ! x", Mode::Normal);
    chars(&mut editor, "gw");
    assert!(editor.labels().is_none());
    assert_eq!(
        editor.handle_key(Key::new(KeyCode::Enter)),
        Outcome::Submit(SubmitKind::Default)
    );
}

fn words(targets: usize) -> String {
    (0..=targets)
        .map(|i| format!("word{i:03}"))
        .collect::<Vec<_>>()
        .join(" ")
}

#[test]
fn an_absent_prefix_at_an_exact_alphabet_boundary_cancels_instead_of_hiding_every_label() {
    for (targets, prefix) in [(26, 'b'), (52, 'c'), (650, 'z')] {
        for mode in [Mode::Normal, Mode::Select] {
            let text = words(targets);
            let mut editor = freshly_typed(&text, Mode::Normal);
            chars(&mut editor, "gg");
            if mode == Mode::Select {
                chars(&mut editor, "v");
            }
            let selection = editor.selection();
            chars(&mut editor, "gw");
            let (labels, _) = editor.labels().unwrap();
            assert_eq!(labels.len(), targets);
            assert!(!labels.iter().any(|(label, _)| label.starts_with(prefix)));
            chars(&mut editor, &prefix.to_string());
            assert!(
                editor.labels().is_none(),
                "{targets} targets must reject prefix {prefix}"
            );
            assert_eq!(editor.selection(), selection);
            assert_eq!(editor.mode(), mode);
            assert_eq!(editor.text(), text);
            assert_eq!(
                editor.handle_key(Key::new(KeyCode::Enter)),
                Outcome::Submit(SubmitKind::Default)
            );
        }
    }
}

#[test]
fn the_first_real_label_in_a_new_prefix_group_still_jumps_and_filters_the_overlay() {
    for mode in [Mode::Normal, Mode::Select] {
        let text = words(27);
        let mut editor = freshly_typed(&text, Mode::Normal);
        chars(&mut editor, "gg");
        if mode == Mode::Select {
            chars(&mut editor, "v");
        }
        chars(&mut editor, "gwb");
        let (labels, prefix) = editor.labels().unwrap();
        assert_eq!(prefix, Some('b'));
        assert_eq!(labels.last(), Some(&("ba".into(), 216)));
        let body = render_body(&editor, 300);
        assert!(
            body[0].starts_with("word000 word001"),
            "nonmatching a-labels disappear"
        );
        assert!(body[0].ends_with("bard027"));
        chars(&mut editor, "a");
        assert_eq!(editor.mode(), mode);
        assert_eq!(editor.cursor_offset(), 222);
        assert_eq!(
            selection_text(&editor).as_deref(),
            Some(if mode == Mode::Normal {
                "word027"
            } else {
                &text
            })
        );
        assert!(editor.labels().is_none());
    }
}

#[test]
fn labels_keep_alphabet_order_and_stop_at_zz_even_with_more_targets() {
    for targets in [675, 676, 677] {
        for mode in [Mode::Normal, Mode::Select] {
            let text = words(targets);
            let mut editor = freshly_typed(&text, Mode::Normal);
            chars(&mut editor, "gg");
            if mode == Mode::Select {
                chars(&mut editor, "v");
            }
            chars(&mut editor, "gw");
            let (labels, prefix) = editor.labels().unwrap();
            assert_eq!(prefix, None);
            assert_eq!(labels.len(), targets.min(676));
            for (i, (label, offset)) in labels.iter().enumerate() {
                let expected: String = [
                    char::from(b'a' + (i / 26) as u8),
                    char::from(b'a' + (i % 26) as u8),
                ]
                .into_iter()
                .collect();
                assert_eq!(label, &expected);
                assert_eq!(*offset, (i + 1) * 8);
            }
            assert_eq!(editor.labels(), Some((labels.clone(), None)));
            chars(&mut editor, "z");
            assert_eq!(editor.labels(), Some((labels, Some('z'))));
            let selection = editor.selection();
            chars(&mut editor, "z");
            assert!(editor.labels().is_none());
            assert_eq!(editor.mode(), mode);
            assert_eq!(editor.text(), text);
            if targets < 676 {
                assert_eq!(editor.selection(), selection, "zz is not present");
            } else {
                assert_eq!(editor.cursor_offset(), 676 * 8 + 6);
                assert_eq!(
                    selection_text(&editor).as_deref(),
                    Some(if mode == Mode::Normal {
                        "word676"
                    } else {
                        &text[..676 * 8 + 7]
                    })
                );
            }
        }
    }
}

#[test]
fn escape_cancels_pending_g_and_each_label_stage_before_reaching_the_host() {
    for pending in ["g", "gw", "gwa"] {
        for mode in [Mode::Normal, Mode::Select] {
            let mut editor = freshly_typed("the dog goes", mode);
            let selection = editor.selection();
            chars(&mut editor, pending);
            assert_eq!(editor.handle_key(Key::new(KeyCode::Esc)), Outcome::Handled);
            assert!(editor.labels().is_none());
            assert_eq!(editor.selection(), selection);
            assert_eq!(editor.mode(), mode);
            if mode == Mode::Select {
                assert_eq!(editor.handle_key(Key::new(KeyCode::Esc)), Outcome::Handled);
                assert_eq!(editor.mode(), Mode::Normal);
            }
            assert_eq!(editor.handle_key(Key::new(KeyCode::Esc)), Outcome::Escape);
        }
    }
}

#[test]
fn submit_keys_cancel_pending_jump_without_submitting_until_the_next_press() {
    for pending in ["g", "gw", "gwa"] {
        for mode in [Mode::Normal, Mode::Select] {
            for (alt, kind) in [(false, SubmitKind::Default), (true, SubmitKind::FollowUp)] {
                let mut editor = freshly_typed("the dog goes", mode);
                chars(&mut editor, pending);
                let mut enter = Key::new(KeyCode::Enter);
                enter.alt = alt;
                assert_eq!(editor.handle_key(enter), Outcome::Handled);
                assert!(editor.labels().is_none());
                assert_eq!(editor.mode(), mode);
                assert_eq!(editor.handle_key(enter), Outcome::Submit(kind));
            }
        }
    }
}

#[test]
fn invalid_or_modified_label_keys_cancel_without_running_an_editor_command() {
    for pending in ["gw", "gwa"] {
        for key in [
            Key::char('z'),
            Key::char('!'),
            Key::new(KeyCode::Tab),
            Key {
                ctrl: true,
                ..Key::char('a')
            },
        ] {
            let mut editor = freshly_typed("the dog goes", Mode::Normal);
            let selection = editor.selection();
            chars(&mut editor, pending);
            assert_eq!(editor.handle_key(key), Outcome::Handled);
            assert!(editor.labels().is_none());
            assert_eq!(editor.mode(), Mode::Normal);
            assert_eq!(editor.selection(), selection);
            assert_eq!(editor.text(), "the dog goes");
        }
    }
}

#[test]
fn external_editor_cancels_each_jump_stage_immediately() {
    for pending in ["g", "gw", "gwa"] {
        for mode in [Mode::Normal, Mode::Select] {
            let mut editor = freshly_typed("the dog goes", mode);
            chars(&mut editor, pending);
            let key = Key {
                ctrl: true,
                ..Key::char('g')
            };
            assert_eq!(editor.handle_key(key), Outcome::ExternalEditor);
            assert!(editor.labels().is_none());
            editor.set_text("replacement");
            assert_eq!(
                editor.handle_key(Key::new(KeyCode::Enter)),
                Outcome::Submit(SubmitKind::Default)
            );
        }
    }
}

#[test]
fn fresh_eof_reverse_labels_are_visible_in_a_narrow_editor_widget() {
    let mut editor = freshly_typed("the dog goes", Mode::Normal);
    chars(&mut editor, "gw");
    let area = Rect::new(0, 0, 10, 4);
    let mut buffer = Buffer::empty(area);
    let cursor = EditorView {
        editor: &editor,
        styles: editor_styles(),
    }
    .render_with_cursor(area, &mut buffer);
    assert!(cursor.is_some());
    // Only two body rows fit: the closest reverse target is still visible.
    let row: String = (1..9).map(|x| buffer[(x, 2)].symbol()).collect();
    assert!(row.starts_with("aaes"), "{row:?}");
    assert_eq!(buffer[(1, 2)].fg, Color::Red);
    chars(&mut editor, "aa");
    assert_eq!(selection_text(&editor).as_deref(), Some("goes"));
}
