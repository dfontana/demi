//! Every S6 case, with Pi-only expectations rewritten against Helix 25.07.1.
//! T/R/H/D ids retain their spike identity; see DIVERGENCES.md for the
//! source-backed rationale. No test is ignored. Extra regression cases follow.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;

use super::layout::rows;
use super::view as editor_view;
use super::{Direction, Editor, HistoryAction, Mode, Outcome, SubmitKind};

mod gw;
mod support;
mod view;

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

/// `<esc>`, `<enter>`, `<a-enter>`, `<s-enter>`, `<c-g>`, `<bs>`, `<left>` … else literal chars.
fn parse(keys: &str) -> Vec<KeyEvent> {
    let mut out = Vec::new();
    let mut it = keys.chars().peekable();
    while let Some(c) = it.next() {
        if c != '<' || it.peek().is_none() {
            out.push(key(KeyCode::Char(c)));
            continue;
        }
        let tok: String = it.by_ref().take_while(|c| *c != '>').collect();
        let (modifier, name) = match tok.split_once('-') {
            Some((m @ ("a" | "c" | "s"), n)) => (m, n),
            _ => ("", tok.as_str()),
        };
        let code = match name {
            "esc" => KeyCode::Esc,
            "enter" => KeyCode::Enter,
            "bs" => KeyCode::Backspace,
            "del" => KeyCode::Delete,
            "tab" => KeyCode::Tab,
            "left" => KeyCode::Left,
            "right" => KeyCode::Right,
            "up" => KeyCode::Up,
            "down" => KeyCode::Down,
            "home" => KeyCode::Home,
            "end" => KeyCode::End,
            "lt" => KeyCode::Char('<'),
            n if n.chars().count() == 1 => KeyCode::Char(n.chars().next().unwrap()),
            n => panic!("unknown key {n}"),
        };
        let modifiers = match modifier {
            "a" => KeyModifiers::ALT,
            "c" => KeyModifiers::CONTROL,
            "s" => KeyModifiers::SHIFT,
            _ => KeyModifiers::NONE,
        };
        out.push(KeyEvent::new(code, modifiers));
    }
    out
}

fn press(ed: &mut Editor, keys: &str) -> Vec<Outcome> {
    parse(keys)
        .into_iter()
        .map(|event| ed.handle_key(event))
        .collect()
}

/// Render through the real draw helper into a test buffer. `width`
/// retains the former helper's convention: content plus its cursor column.
fn rendered_body(editor: &Editor, width: usize) -> Vec<String> {
    let content_width = width.saturating_sub(1);
    let visual_rows = rows(editor, content_width);
    let area = Rect::new(
        0,
        0,
        (content_width + 3) as u16,
        (visual_rows.len() + 2) as u16,
    );
    let mut buffer = Buffer::empty(area);
    editor_view::draw(editor, area, &mut buffer, Style::new());
    (0..visual_rows.len())
        .map(|row| {
            (1..=content_width)
                .map(|x| buffer[(x as u16, row as u16 + 1)].symbol())
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .collect()
}

#[test]
fn prompt_stash_keeps_mode_selection_and_undo() {
    let mut ed = Editor::new(" café\n  ");
    press(&mut ed, "<esc>gglvll");
    let text = ed.text();
    let selection = ed.sel.clone();
    assert_eq!(ed.mode(), Mode::Select);

    let stash = ed.stash_prompt().unwrap();
    assert_eq!(ed.mode(), Mode::Select);
    assert_eq!(ed.text(), "");
    press(&mut ed, "u");
    assert_eq!(ed.text(), text);
    assert_eq!(ed.sel, selection);
    press(&mut ed, "U");
    assert_eq!(ed.text(), "");

    ed.restore_prompt(stash);
    assert_eq!(ed.mode(), Mode::Select);
    assert_eq!(ed.text(), text);
    assert_eq!(ed.sel, selection);
    press(&mut ed, "u");
    assert_eq!(ed.text(), "");
    press(&mut ed, "U");
    assert_eq!(ed.text(), text);
    assert_eq!(ed.sel, selection);
}

#[test]
fn is_inserting_tracks_mode_without_changing_mode_api() {
    let mut ed = Editor::new("");
    assert!(ed.is_inserting());
    assert_eq!(ed.mode(), Mode::Insert);

    press(&mut ed, "<esc>");
    assert!(!ed.is_inserting());
    assert_eq!(ed.mode(), Mode::Normal);

    press(&mut ed, "i");
    assert!(ed.is_inserting());
    assert_eq!(ed.mode(), Mode::Insert);
}

/// Pi `moveToCol`, in Helix keys: `gh` then `l` × n (after entering Normal).
fn col(n: usize) -> String {
    format!("<esc>gh{}", "l".repeat(n))
}

#[test]
fn literal_paste_is_atomic_normalized_and_never_dispatches_keys() {
    let payload = "%diINJECTED\r\n\r\u{1b}[31m表🙂";
    let pasted = "%diINJECTED\n\n\u{1b}[31m表🙂";
    for mode in [Mode::Insert, Mode::Normal, Mode::Select] {
        let mut ed = Editor::new("original");
        if mode != Mode::Insert {
            press(&mut ed, "<esc>%");
            ed.mode = mode;
        }
        ed.paste(payload);
        let (text, after) = match mode {
            // Helix: Insert/Select paste at the cursor, Normal before the selection.
            Mode::Insert => (format!("original{pasted}"), Mode::Insert),
            Mode::Normal => (format!("{pasted}original"), Mode::Normal),
            Mode::Select => (format!("origina{pasted}l"), Mode::Normal),
        };
        assert_eq!(ed.text(), text);
        assert_eq!(ed.mode(), after);
        ed.undo_redo(HistoryAction::Undo);
        assert_eq!(ed.text(), "original");
        ed.undo_redo(HistoryAction::Redo);
        assert_eq!(ed.text(), text);
    }
}

#[test]
fn normal_paste_selects_the_text_and_linewise_paste_goes_to_line_start() {
    let mut ed = Editor::new("one\ntwo");
    press(&mut ed, "<esc>gh");
    ed.paste("X\r\n");
    assert_eq!(ed.text(), "one\nX\ntwo");
    assert_eq!(ed.selection_text().as_deref(), Some("X\n"));
    assert_eq!(ed.mode(), Mode::Normal);
    press(&mut ed, "u");
    assert_eq!(ed.text(), "one\ntwo");
    let mut ed = Editor::new("one two");
    press(&mut ed, "<esc>b");
    ed.paste("new ");
    assert_eq!(ed.text(), "one new two");
    assert_eq!(ed.selection_text().as_deref(), Some("new "));
}

#[test]
fn literal_paste_in_normal_mode_never_overwrites_the_cursor_character() {
    let mut ed = Editor::new("PRIVATE DRAFT");
    press(&mut ed, "<esc>");
    ed.paste("X");
    assert_eq!(ed.text(), "PRIVATE DRAFTX");
    let mut ed = Editor::new("PRIVATE DRAFT");
    press(&mut ed, &col(8));
    ed.paste("X");
    assert_eq!(ed.text(), "PRIVATE XDRAFT");
}

#[test]
fn literal_paste_cancels_pending_commands_and_isolates_undo_from_typing() {
    let mut ed = Editor::new("");
    press(&mut ed, "before");
    ed.paste("\n pasted\n");
    press(&mut ed, "after<esc>u");
    assert_eq!(ed.text(), "before\n pasted\n");
    press(&mut ed, "u");
    assert_eq!(ed.text(), "before");
    press(&mut ed, "u");
    assert_eq!(ed.text(), "");
    press(&mut ed, "r");
    ed.paste("literal");
    assert!(matches!(ed.pending, super::Pending::None));
    assert_eq!(ed.text(), "literal");
}

#[test]
fn select_paste_inserts_at_every_cursor_and_preserves_private_sentinel() {
    use helix_core::{Range, Selection};
    let mut ed = Editor::new("a表c🙂e\r");
    ed.mode = Mode::Select;
    ed.set_sel(Selection::new(
        vec![Range::new(1, 2), Range::new(3, 4)].into(),
        1,
    ));
    ed.paste("\nQ\r");
    assert_eq!(ed.text(), "a\nQ\n表c\nQ\n🙂e\r");
    assert_eq!(ed.selection_snapshot().len(), 2);
    assert_eq!(ed.mode(), Mode::Normal);
    assert_eq!(ed.doc.slice(ed.input_end()..), super::SENTINEL);
    ed.undo_redo(HistoryAction::Undo);
    assert_eq!(ed.text(), "a表c🙂e\r");
    ed.mode = Mode::Insert;
    ed.paste("X");
    assert_eq!(ed.text(), "aX表cX🙂e\r");
}

const W: usize = 32;
const WRAPPED: &str = "alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu";

#[track_caller]
fn check(
    text: &str,
    keys: &str,
    want_text: &str,
    cursor: (usize, usize),
    mode: Mode,
    sel: Option<&str>,
) -> Editor {
    let mut ed = Editor::new(text);
    press(&mut ed, keys);
    assert_eq!(ed.text(), want_text, "text");
    assert_eq!(ed.cursor(), cursor, "cursor");
    assert_eq!(ed.mode(), mode, "mode");
    if let Some(s) = sel {
        assert_eq!(ed.selection_text().as_deref(), Some(s), "selection");
    }
    ed
}

// ── T: owner's black-box tests ─────────────────────────────────────────────

#[test]
fn t01_wrap_reflows_while_deleting_one_char_at_a_time() {
    let mut ed = Editor::new(WRAPPED);
    press(&mut ed, &col(12));
    assert_eq!(
        rendered_body(&ed, W),
        [
            "alpha beta gamma delta epsilon",
            "zeta eta theta iota kappa",
            "lambda mu"
        ]
    );
    let expect: [&[&str]; 5] = [
        &[
            "alpha beta gmma delta epsilon",
            "zeta eta theta iota kappa",
            "lambda mu",
        ],
        &[
            "alpha beta gma delta epsilon",
            "zeta eta theta iota kappa",
            "lambda mu",
        ],
        &[
            "alpha beta ga delta epsilon",
            "zeta eta theta iota kappa",
            "lambda mu",
        ],
        &[
            "alpha beta g delta epsilon",
            "zeta eta theta iota kappa",
            "lambda mu",
        ],
        &[
            "alpha beta gdelta epsilon zeta",
            "eta theta iota kappa lambda mu",
        ],
    ];
    for body in expect {
        press(&mut ed, "d");
        assert_eq!(rendered_body(&ed, W), body);
    }
}

#[test]
fn t02_repeated_delete_equals_selection_delete() {
    let mut a = Editor::new(WRAPPED);
    press(&mut a, &format!("{}dddddddd", col(12)));
    let mut b = Editor::new(WRAPPED);
    press(&mut b, &format!("{}v{}d", col(12), "l".repeat(7)));
    assert_eq!(
        (a.text(), a.cursor(), rendered_body(&a, W)),
        (b.text(), b.cursor(), rendered_body(&b, W))
    );
    assert_eq!(
        rendered_body(&b, W),
        [
            "alpha beta gta epsilon zeta",
            "eta theta iota kappa lambda mu"
        ]
    );
}

#[test]
fn t03_pulls_next_word_up_after_delete_near_wrap() {
    let mut ed = Editor::new(WRAPPED);
    press(&mut ed, &format!("{}ddddd", col(23)));
    assert_eq!(
        ed.text(),
        "alpha beta gamma delta on zeta eta theta iota kappa lambda mu"
    );
    assert_eq!(
        rendered_body(&ed, W),
        [
            "alpha beta gamma delta on zeta",
            "eta theta iota kappa lambda mu"
        ]
    );
}

#[test]
fn t04_reflows_hard_wrap_boundary() {
    let mut ed = Editor::new("alpha beta boundarywordxyz omega theta iota kappa");
    press(&mut ed, &col(20));
    assert_eq!(
        rendered_body(&ed, W),
        ["alpha beta boundarywordxyz", "omega theta iota kappa"]
    );
    press(&mut ed, "dddddd");
    assert_eq!(ed.text(), "alpha beta boundaryw omega theta iota kappa");
    assert_eq!(
        rendered_body(&ed, W),
        ["alpha beta boundaryw omega", "theta iota kappa"]
    );
}

#[test]
fn t05_normal_d_then_printable_ignored_until_insert() {
    let mut ed = check(
        "abc def ghi",
        &format!("{}d", col(1)),
        "ac def ghi",
        (0, 1),
        Mode::Normal,
        None,
    );
    assert_eq!(press(&mut ed, "Z"), [Outcome::Ignored]);
    assert_eq!(ed.text(), "ac def ghi");
    press(&mut ed, "iX");
    assert_eq!((ed.text().as_str(), ed.cursor()), ("aXc def ghi", (0, 2)));
}

#[test]
fn t06_select_d_deletes_inclusive_selection() {
    let mut ed = check(
        "abcdef ghij",
        &format!("{}vlld", col(2)),
        "abf ghij",
        (0, 2),
        Mode::Normal,
        None,
    );
    press(&mut ed, "Z");
    assert_eq!(ed.text(), "abf ghij");
}

#[test]
fn t07_c_deletes_selection_then_inserts() {
    check(
        "abcdef ghij",
        &format!("{}vllcXYZ", col(2)),
        "abXYZf ghij",
        (0, 5),
        Mode::Insert,
        None,
    );
}

#[test]
fn t08_r_replaces_char_without_insert_helix_cursor() {
    // Pi asserts cursor col 7 (artifact of delete+insert); Helix keeps it on the char. See d01.
    let mut ed = check(
        "alpha beta gamma delta epsilon zeta",
        &format!("{}rB", col(6)),
        "alpha Beta gamma delta epsilon zeta",
        (0, 6),
        Mode::Normal,
        None,
    );
    assert_eq!(
        rendered_body(&ed, W),
        ["alpha Beta gamma delta epsilon", "zeta"]
    );
    press(&mut ed, "z");
    assert_eq!(ed.text(), "alpha Beta gamma delta epsilon zeta");
}

#[test]
fn t09_d_at_line_end_joins_lines() {
    let ed = check(
        "alpha beta gamma\nzeta eta theta iota kappa",
        // gl stops on the last non-newline grapheme. Explicitly select
        // the newline before deleting (commands::goto_line_end_impl).
        "<esc>ggglld",
        "alpha beta gammazeta eta theta iota kappa",
        (0, 16),
        Mode::Normal,
        None,
    );
    assert_eq!(
        rendered_body(&ed, W),
        ["alpha beta gammazeta eta theta", "iota kappa"]
    );
}

#[test]
fn t10_gh_and_gl_are_logical_on_wrapped_line() {
    let mut ed = check(
        "alpha beta gamma delta epsilon zeta",
        "<esc>gggl",
        "alpha beta gamma delta epsilon zeta",
        (0, 34),
        Mode::Normal,
        Some("a"),
    );
    assert_eq!(
        rendered_body(&ed, W),
        ["alpha beta gamma delta epsilon", "zeta"]
    );
    press(&mut ed, "gh");
    assert_eq!(ed.cursor(), (0, 0));
}

#[test]
fn vim_line_aliases_are_not_bound() {
    let mut ed = Editor::new("alpha beta");
    press(&mut ed, "<esc>ghll");
    assert_eq!(press(&mut ed, "0$"), [Outcome::Ignored, Outcome::Ignored]);
    assert_eq!(ed.cursor(), (0, 2));
    assert_eq!(ed.text(), "alpha beta");
}

#[test]
fn t11_word_motions_logical() {
    let mut ed = Editor::new("alpha beta gamma delta epsilon zeta");
    press(&mut ed, "<esc>ggw");
    assert_eq!(ed.cursor(), (0, 5));
    assert_eq!(ed.selection_text().as_deref(), Some("alpha "));
    press(&mut ed, "e");
    assert_eq!(ed.cursor(), (0, 9));
    press(&mut ed, "b");
    assert_eq!(ed.cursor(), (0, 6));
}

#[test]
fn t12_gg_ge_buffer_start_end() {
    let mut ed = Editor::new("alpha beta gamma\ndelta epsilon zeta");
    press(&mut ed, "<esc>gg");
    assert_eq!(ed.cursor(), (0, 0));
    press(&mut ed, "ge");
    assert_eq!(ed.cursor(), (1, 0));
}

#[track_caller]
fn grapheme_delete(text: &str) {
    let ed = check(
        text,
        &format!("{}d", col(6)),
        "alpha  beta gamma delta epsilon zeta",
        (0, 6),
        Mode::Normal,
        None,
    );
    assert_eq!(
        rendered_body(&ed, W),
        ["alpha  beta gamma delta", "epsilon zeta"]
    );
}
#[test]
fn t15_delete_emoji_grapheme() {
    grapheme_delete("alpha 🙂 beta gamma delta epsilon zeta");
}
#[test]
fn t16_delete_combining_grapheme() {
    grapheme_delete("alpha e\u{301} beta gamma delta epsilon zeta");
}
#[test]
fn t17_delete_wide_cjk_grapheme() {
    grapheme_delete("alpha 表 beta gamma delta epsilon zeta");
}

// ── R: README behaviours ───────────────────────────────────────────────────

#[test]
fn r01_starts_in_insert_and_types() {
    check("", "hi", "hi", (0, 2), Mode::Insert, None);
}
#[test]
fn r02_escape_insert_to_normal_keeps_cursor() {
    let ed = check("", "hi<esc>", "hi", (0, 2), Mode::Normal, None);
    assert_eq!(ed.mode_label(), "NORMAL");
}
#[test]
fn r03_escape_select_to_normal() {
    check(
        "hello",
        "<esc>ghvll<esc>",
        "hello",
        (0, 2),
        Mode::Normal,
        None,
    );
}
#[test]
fn r04_escape_in_normal_goes_to_host() {
    let mut ed = Editor::new("x");
    assert_eq!(
        press(&mut ed, "<esc><esc>"),
        [Outcome::Handled, Outcome::Escape]
    );
}
#[test]
fn r05_i_inserts_before_selection() {
    check(
        "hello world",
        "<esc>ghvllliX",
        "Xhello world",
        (0, 1),
        Mode::Insert,
        None,
    );
}
#[test]
fn r06_a_appends_after_selection() {
    check(
        "hello world",
        "<esc>ghvllllaX",
        "helloX world",
        (0, 6),
        Mode::Insert,
        None,
    );
}
#[test]
fn r07_a_appends_after_cursor() {
    check("abc", "<esc>ghaX", "aXbc", (0, 2), Mode::Insert, None);
}
#[test]
fn r08_o_opens_below() {
    check(
        "one\ntwo",
        "<esc>ggoX",
        "one\nX\ntwo",
        (1, 1),
        Mode::Insert,
        None,
    );
}
#[test]
fn r09_big_o_opens_above() {
    check(
        "one\ntwo",
        "<esc>ggjOX",
        "one\nX\ntwo",
        (1, 1),
        Mode::Insert,
        None,
    );
}
#[test]
fn r10_x_selects_line_without_changing_mode() {
    check(
        "one\ntwo\nthree",
        "<esc>ggx",
        "one\ntwo\nthree",
        (0, 3),
        Mode::Normal,
        Some("one\n"),
    );
}
#[test]
fn r11_x_repeated_extends() {
    check(
        "one\ntwo\nthree",
        "<esc>ggxx",
        "one\ntwo\nthree",
        (1, 3),
        Mode::Normal,
        Some("one\ntwo\n"),
    );
}
#[test]
fn r12_x_then_d_deletes_line() {
    check(
        "one\ntwo\nthree",
        "<esc>ggxd",
        "two\nthree",
        (0, 0),
        Mode::Normal,
        None,
    );
}
#[test]
fn r13_y_yanks_selection_and_returns_to_normal() {
    let mut ed = Editor::new("hello world");
    let out = press(&mut ed, "<esc>ghvllllly");
    assert_eq!(out.last(), Some(&Outcome::Yank("hello ".into())));
    assert_eq!(ed.mode(), Mode::Normal);
}
#[test]
fn r14_y_in_normal_yanks_the_block_cursor() {
    let mut ed = Editor::new("hello");
    assert_eq!(
        press(&mut ed, "<esc>ghy").last(),
        Some(&Outcome::Yank("h".into()))
    );
}
#[test]
fn r15_indent_cursor_line() {
    check("a\nb", "<esc>gg>", "  a\nb", (0, 2), Mode::Normal, None);
}
#[test]
fn r16_unindent_up_to_two_spaces() {
    check("    a", "<esc>gh<lt>", "  a", (0, 0), Mode::Normal, None);
}
#[test]
fn r17_indent_selected_lines() {
    check(
        "a\nb\nc",
        "<esc>ggxx>",
        "  a\n  b\nc",
        (1, 3),
        Mode::Normal,
        Some("a\n  b\n"),
    );
}
#[test]
fn indent_edits_shared_and_adjacent_cursor_lines_once() {
    use helix_core::{Range, Selection};

    let mut ed = Editor::new("abcdef\nxyz\nuntouched");
    ed.set_sel(Selection::new(
        vec![Range::new(0, 1), Range::new(3, 4), Range::new(7, 8)].into(),
        1,
    ));
    ed.indent(super::IndentAction::Indent);
    assert_eq!(ed.text(), "  abcdef\n  xyz\nuntouched");
    ed.indent(super::IndentAction::Unindent);
    assert_eq!(ed.text(), "abcdef\nxyz\nuntouched");
}

#[test]
fn r18_star_sets_search_from_selection_without_moving() {
    check(
        "foo bar foo baz",
        "<esc>ghmiw*",
        "foo bar foo baz",
        (0, 2),
        Mode::Normal,
        Some("foo"),
    );
}
#[test]
fn r19_n_wraps() {
    check(
        "foo bar foo baz",
        "<esc>ghmiw*nn",
        "foo bar foo baz",
        (0, 2),
        Mode::Normal,
        Some("foo"),
    );
}
#[test]
fn r20_big_n_goes_back() {
    check(
        "foo bar foo baz",
        "<esc>ghmiw*nN",
        "foo bar foo baz",
        (0, 2),
        Mode::Normal,
        Some("foo"),
    );
}
#[test]
fn r21_star_is_word_bounded() {
    check(
        "foo food foo",
        "<esc>ghmiw*n",
        "foo food foo",
        (0, 11),
        Mode::Normal,
        Some("foo"),
    );
}
#[test]
fn r22_s_selects_regex_match_primary_first() {
    let ed = check(
        "a1 b22 c333",
        "<esc>%s\\d+<enter>",
        "a1 b22 c333",
        (0, 1),
        Mode::Normal,
        Some("1"),
    );
    assert_eq!(
        ed.selection_snapshot().len(),
        3,
        "helix s selects every match"
    );
}
#[test]
fn r23_slash_enters_insert_with_slash() {
    check("", "<esc>/", "/", (0, 1), Mode::Insert, None);
}
#[test]
fn r24_select_mode_label_counts_chars() {
    let ed = check(
        "hello",
        "<esc>ghvl",
        "hello",
        (0, 1),
        Mode::Select,
        Some("he"),
    );
    assert_eq!(ed.mode_label(), "SELECT (2)");
}
#[test]
fn r25_select_mode_w_extends() {
    check(
        "alpha beta",
        "<esc>ghvw",
        "alpha beta",
        (0, 5),
        Mode::Select,
        Some("alpha "),
    );
}
#[test]
fn r26_j_k_move_lines() {
    let mut ed = check(
        "abc\ndef",
        "<esc>gglj",
        "abc\ndef",
        (1, 1),
        Mode::Normal,
        None,
    );
    press(&mut ed, "k");
    assert_eq!(ed.cursor(), (0, 1));
}
#[test]
fn r27_unknown_g_suffix_ignored() {
    check("abc", "<esc>ghgz", "abc", (0, 0), Mode::Normal, None);
}
#[test]
fn r28_submit_keys() {
    let mut ed = Editor::new("");
    assert_eq!(
        press(&mut ed, "<enter>"),
        [Outcome::Submit(SubmitKind::Default)]
    );
    assert_eq!(
        press(&mut ed, "<a-enter>"),
        [Outcome::Submit(SubmitKind::FollowUp)]
    );
    press(&mut ed, "a<s-enter>b");
    assert_eq!(ed.text(), "a\nb");
    assert_eq!(
        press(&mut ed, "<esc><enter>"),
        [Outcome::Handled, Outcome::Submit(SubmitKind::Default)]
    );
}
#[test]
fn r29_ctrl_g_external_editor_any_mode() {
    let mut ed = Editor::new("x");
    assert_eq!(press(&mut ed, "<c-g>"), [Outcome::ExternalEditor]);
    assert_eq!(press(&mut ed, "<esc>g<c-g>")[2], Outcome::ExternalEditor);
    ed.set_text("from $EDITOR");
    assert_eq!(ed.text(), "from $EDITOR");
}
#[test]
fn r31_insert_backspace_and_arrows() {
    check("abc", "<bs><left>X", "aXb", (0, 2), Mode::Insert, None);
}
#[test]
fn r32_prompt_escape_cancels() {
    let ed = check("abc", "<esc>sb<esc>", "abc", (0, 3), Mode::Normal, None);
    assert!(ed.prompt().is_none());
}

// ── H: Helix extras from helix-core ────────────────────────────────────────

#[test]
fn h01_undo_redo() {
    let mut ed = check("abc", "<esc>ghdu", "abc", (0, 0), Mode::Normal, None);
    press(&mut ed, "U");
    assert_eq!(ed.text(), "bc");
}
#[test]
fn h02_insert_session_is_one_undo_step() {
    check("", "hello<esc>u", "", (0, 0), Mode::Normal, None);
}
#[test]
fn h03_multicursor_c_then_insert() {
    check(
        "ab\ncd",
        "<esc>ggCiX<esc>",
        "Xab\nXcd",
        (1, 1),
        Mode::Normal,
        None,
    );
}
#[test]
fn h04_s_all_matches_then_change() {
    check(
        "a1 b22",
        "<esc>%s\\d+<enter>cN<esc>",
        "aN bN",
        (0, 2),
        Mode::Normal,
        None,
    );
}
#[test]
fn h05_match_inside_word() {
    check(
        "foo bar",
        "<esc>ghllllmiw",
        "foo bar",
        (0, 6),
        Mode::Normal,
        Some("bar"),
    );
}
#[test]
fn h06_select_all_delete() {
    check("foo\nbar", "<esc>%d", "", (0, 0), Mode::Normal, None);
}
#[test]
fn h07_keep_primary() {
    let ed = check("ab\ncd", "<esc>ggC,", "ab\ncd", (1, 0), Mode::Normal, None);
    assert_eq!(ed.selection_snapshot().len(), 1);
}
#[test]
fn h08_r_in_select_replaces_every_grapheme() {
    check(
        "abc",
        "<esc>ghvlrx",
        "xxc",
        (0, 1),
        Mode::Normal,
        Some("xx"),
    );
}

// ── D: previously ignored Pi cases, now Helix expectations ────────────────

#[test]
fn d01_replace_keeps_cursor_on_the_replaced_char() {
    check(
        "alpha beta",
        &format!("{}rB", col(6)),
        "alpha Beta",
        (0, 6),
        Mode::Normal,
        Some("B"),
    );
}
#[test]
fn d02_word_motion_stops_before_punctuation() {
    check(
        "foo, bar",
        "<esc>ghw",
        "foo, bar",
        (0, 2),
        Mode::Normal,
        Some("foo"),
    );
}
#[test]
fn d03_word_motion_stops_before_newline() {
    check(
        "foo\nbar",
        "<esc>ggw",
        "foo\nbar",
        (0, 2),
        Mode::Normal,
        Some("foo"),
    );
}
#[test]
fn r33_j_from_line_end_clamps_like_pi() {
    check(
        "abcdef\nab\nx",
        "<esc>ggglj",
        "abcdef\nab\nx",
        (1, 2),
        Mode::Normal,
        None,
    );
}
#[test]
fn d05_v_y_yanks_one_grapheme() {
    let mut ed = Editor::new("abc");
    assert_eq!(
        press(&mut ed, "<esc>ghvy").last(),
        Some(&Outcome::Yank("a".into()))
    );
}
#[test]
fn d06_previous_search_starts_before_the_selection() {
    check(
        "foo bar foo baz",
        "<esc>ghmiw*n*N",
        "foo bar foo baz",
        (0, 2),
        Mode::Normal,
        Some("foo"),
    );
}

// ── Source-alignment and API regressions ──────────────────────────────────

#[test]
fn normal_word_motion_selects_then_delete_consumes_the_selection() {
    check(
        "alpha beta gamma",
        "<esc>ggwd",
        "beta gamma",
        (0, 0),
        Mode::Normal,
        Some("b"),
    );
}

#[test]
fn select_word_motion_keeps_anchor_normal_word_motion_reanchors() {
    check(
        "alpha beta gamma",
        "<esc>ggwe",
        "alpha beta gamma",
        (0, 9),
        Mode::Normal,
        Some(" beta"),
    );
    check(
        "alpha beta gamma",
        "<esc>ggvwe",
        "alpha beta gamma",
        (0, 9),
        Mode::Select,
        Some("alpha beta"),
    );
}

#[test]
fn normal_char_motion_collapses_but_select_motion_extends() {
    check("abc", "<esc>ggll", "abc", (0, 2), Mode::Normal, Some("c"));
    check(
        "abc",
        "<esc>ggvll",
        "abc",
        (0, 2),
        Mode::Select,
        Some("abc"),
    );
}

#[test]
fn gl_d_deletes_last_character_not_newline() {
    check(
        "one\ntwo",
        "<esc>gggld",
        "on\ntwo",
        (0, 2),
        Mode::Normal,
        Some("\n"),
    );
}

#[test]
fn append_escape_steps_back_but_insert_escape_does_not() {
    check(
        "abc",
        "<esc>ggaX<esc>",
        "aXbc",
        (0, 1),
        Mode::Normal,
        Some("aX"),
    );
    check(
        "abc",
        "<esc>ggiX<esc>",
        "Xabc",
        (0, 1),
        Mode::Normal,
        Some("a"),
    );
}

#[test]
fn linewise_change_opens_a_replacement_line_and_groups_undo() {
    let mut ed = check(
        "one\ntwo",
        "<esc>ggxcX<esc>",
        "X\ntwo",
        (0, 1),
        Mode::Normal,
        None,
    );
    press(&mut ed, "u");
    assert_eq!(ed.text(), "one\ntwo");
    assert_eq!(ed.selection_text().as_deref(), Some("one\n"));
    press(&mut ed, "U");
    assert_eq!(ed.text(), "X\ntwo");
    assert_eq!(ed.doc.slice(ed.input_end()..), super::SENTINEL);
}

#[test]
fn linewise_change_in_select_mode_replaces_above_the_surviving_line() {
    let mut ed = check(
        "first\nmiddle\nlast",
        "<esc>ggjvxcX<esc>",
        "first\nX\nlast",
        (1, 1),
        Mode::Normal,
        None,
    );
    press(&mut ed, "u");
    assert_eq!(ed.text(), "first\nmiddle\nlast");
    assert_eq!(ed.selection_text().as_deref(), Some("middle\n"));
    press(&mut ed, "U");
    assert_eq!(ed.text(), "first\nX\nlast");
    assert_eq!(ed.doc.slice(ed.input_end()..), super::SENTINEL);
}

#[test]
fn changing_the_whole_document_does_not_duplicate_the_private_newline() {
    check("one\ntwo", "<esc>%cX<esc>", "X", (0, 1), Mode::Normal, None);
    check("", "<esc>cX<esc>", "X", (0, 1), Mode::Normal, None);
    check(
        "one\n",
        "<esc>ggxcX<esc>",
        "X\n",
        (0, 1),
        Mode::Normal,
        None,
    );
}

#[test]
fn copy_selection_skips_lines_too_short_for_its_columns() {
    let ed = check(
        "abcd\nx\nwxyz",
        "<esc>ggllC",
        "abcd\nx\nwxyz",
        (2, 2),
        Mode::Normal,
        Some("y"),
    );
    assert_eq!(ed.selection_snapshot().len(), 2);
}

#[test]
fn copy_selection_down_uses_tab_stops_for_visual_columns() {
    let ed = check(
        "a\tbc\n123456",
        "<esc>ggllC",
        "a\tbc\n123456",
        (1, 4),
        Mode::Normal,
        Some("5"),
    );
    assert_eq!(ed.selection_snapshot().len(), 2);
}

#[test]
fn vertical_motion_remembers_display_column_on_short_lines() {
    check(
        "abcdef\nx\nuvwxyz",
        "<esc>gggljj",
        "abcdef\nx\nuvwxyz",
        (2, 5),
        Mode::Normal,
        Some("z"),
    );
    check(
        "表ab\nx\n表cd",
        "<esc>gglljj",
        "表ab\nx\n表cd",
        (2, 2),
        Mode::Normal,
        Some("d"),
    );

    // Horizontal motion, edits and viewport resizes reset the sticky column.
    let mut ed = Editor::new("abcdef\nx\nuvwxyz");
    ed.set_viewport_width(4);
    press(&mut ed, "<up><up>");
    press(&mut ed, "<down><up>");
    assert_eq!(ed.cursor_offset(), 8);
    press(&mut ed, "<right><down>");
    assert_eq!(ed.cursor_offset(), 13);
    let mut ed = Editor::new("abcdef\nx\nuvwxyz");
    ed.set_viewport_width(4);
    press(&mut ed, "<up><up><bs><down>");
    assert_eq!(ed.text(), "abcdef\n\nuvwxyz");
    assert_eq!(ed.cursor_offset(), 8);
    let mut ed = Editor::new("abcdef\nx\nuvwxyz");
    ed.set_viewport_width(8);
    press(&mut ed, "<up>");
    ed.set_viewport_width(7);
    press(&mut ed, "<up>");
    assert_eq!(ed.cursor_offset(), 1);
}

#[test]
fn vertical_motion_follows_word_and_hard_wrapped_visual_rows() {
    let mut word_wrapped = Editor::new("one two three");
    word_wrapped.set_viewport_width(5);
    assert_eq!(
        super::layout::rows(&word_wrapped, 5)
            .iter()
            .map(|row| row.text.as_str())
            .collect::<Vec<_>>(),
        ["one ", "two ", "three"]
    );
    // The desired column remains five while short wrapped rows clamp to their
    // last grapheme, so the next move visits the adjacent visual row.
    press(&mut word_wrapped, "<up><up><down><down>");
    assert_eq!(word_wrapped.cursor_offset(), 13);
    press(&mut word_wrapped, "<up><up>");
    assert_eq!(word_wrapped.cursor_offset(), 3);
    press(&mut word_wrapped, "<up>");
    assert_eq!(word_wrapped.cursor_offset(), 3, "the top row is a no-op");

    let mut hard_wrapped = Editor::new("abcdefghij");
    hard_wrapped.set_viewport_width(4);
    assert_eq!(
        super::layout::rows(&hard_wrapped, 4)
            .iter()
            .map(|row| row.text.as_str())
            .collect::<Vec<_>>(),
        ["abcd", "efgh", "ij"]
    );
    press(&mut hard_wrapped, "<up><up>");
    assert_eq!(hard_wrapped.cursor_offset(), 2);
    press(&mut hard_wrapped, "<down><down>");
    assert_eq!(hard_wrapped.cursor_offset(), 10);
}

#[test]
fn vertical_motion_uses_tab_stops_and_grapheme_display_widths() {
    let mut tabbed = Editor::new("a\tbc\nx\n界a");
    tabbed.set_viewport_width(6);
    press(&mut tabbed, "<up><up>");
    assert_eq!(
        tabbed.cursor_offset(),
        1,
        "column three lies inside the tab"
    );
    press(&mut tabbed, "<down><down>");
    assert_eq!(tabbed.cursor_offset(), 9);

    let mut wide = Editor::new("界ab\nx\na");
    wide.set_viewport_width(6);
    press(&mut wide, "<up><up>");
    assert_eq!(
        wide.cursor_offset(),
        0,
        "column one lies inside the wide grapheme"
    );
    press(&mut wide, "<down><down>");
    assert_eq!(wide.cursor_offset(), 7);
}

#[test]
fn vertical_motion_walks_empty_trailing_and_crlf_rows_without_crossing_the_sentinel() {
    let mut ed = Editor::new("abcdef\nx\n\nuvwxyz\n");
    ed.set_viewport_width(4);
    for want in [14, 10, 9, 7, 4, 0] {
        press(&mut ed, "<up>");
        assert_eq!(ed.cursor_offset(), want);
    }
    assert_eq!(ed.text(), "abcdef\nx\n\nuvwxyz\n");

    let mut crlf = Editor::new("ab\r\nx\r\n");
    crlf.set_viewport_width(4);
    press(&mut crlf, "<up><up>");
    assert_eq!(crlf.cursor_offset(), 0);
    assert_eq!(crlf.text(), "ab\r\nx\r\n");
    press(&mut crlf, "<down><down>");
    assert_eq!(crlf.cursor_offset(), 7);
    assert_eq!(crlf.doc.slice(crlf.input_end()..), super::SENTINEL);
}

#[test]
fn unmapped_key_preserves_pending_prefix_regex_preview_and_visual_goal() {
    let unknown = KeyEvent::new(KeyCode::F(1), KeyModifiers::NONE);

    let mut jump = Editor::new("the dog goes");
    press(&mut jump, "<esc>g");
    assert_eq!(jump.handle_key(unknown), Outcome::Ignored);
    assert_eq!(jump.handle_key(key(KeyCode::Char('w'))), Outcome::Handled);
    assert!(
        jump.labels().is_some(),
        "F1 must not consume the `g` prefix"
    );

    let mut regex = Editor::new("a1 b22");
    press(&mut regex, "<esc>%s");
    assert_eq!(regex.handle_key(unknown), Outcome::Ignored);
    assert_eq!(regex.handle_key(key(KeyCode::Char('2'))), Outcome::Handled);
    assert_eq!(regex.prompt(), Some("2"));
    assert_eq!(regex.selection_snapshot().len(), 2);

    let mut vertical = Editor::new("abcdef\nxy");
    vertical.set_viewport_width(8);
    press(&mut vertical, "<esc>ggllll");
    vertical.handle_key(key(KeyCode::Down));
    assert_eq!(vertical.cursor_offset(), 9, "short line clamps the cursor");
    assert_eq!(vertical.handle_key(unknown), Outcome::Ignored);
    vertical.handle_key(key(KeyCode::Up));
    assert_eq!(
        vertical.cursor_offset(),
        4,
        "the original display goal survives F1"
    );
}

#[test]
fn vertical_motion_preserves_multicursors_and_normal_j_k_match_arrows() {
    use helix_core::{Range, Selection};

    let mut multiple = Editor::new("abcd\nwxyz\nqrst");
    multiple.set_viewport_width(4);
    multiple.mode = Mode::Insert;
    multiple.set_sel(Selection::new(
        vec![Range::point(1), Range::point(7)].into(),
        0,
    ));
    press(&mut multiple, "<up>");
    assert_eq!(multiple.selection_snapshot().len(), 2);
    assert_eq!(
        multiple
            .selection_snapshot()
            .iter()
            .map(|range| range.2)
            .collect::<Vec<_>>(),
        [1, 2]
    );

    let mut selecting = Editor::new("abcd\nx\nuvwxyz");
    selecting.set_viewport_width(4);
    selecting.mode = Mode::Select;
    selecting.set_sel(Selection::new(vec![Range::new(0, 3)].into(), 0));
    press(&mut selecting, "<down>");
    assert_eq!(selecting.selection_snapshot().len(), 1);
    assert_eq!(selecting.selection_snapshot()[0].0, 0);

    let mut arrow = Editor::new("abcdefghij");
    arrow.set_viewport_width(4);
    press(&mut arrow, "<esc>");
    let mut key_motion = Editor::new("abcdefghij");
    key_motion.set_viewport_width(4);
    press(&mut key_motion, "<esc>");
    arrow.handle_key(key(KeyCode::Up));
    key_motion.handle_key(key(KeyCode::Char('k')));
    assert_eq!(arrow.selection_snapshot(), key_motion.selection_snapshot());
    arrow.handle_key(key(KeyCode::Down));
    key_motion.handle_key(key(KeyCode::Char('j')));
    assert_eq!(arrow.selection_snapshot(), key_motion.selection_snapshot());
}

#[test]
fn visual_column_goals_follow_cursors_when_vertical_movement_reorders_them() {
    for insert in [false, true] {
        let mut ed = Editor::new("abcde\nfghij\nklmno");
        ed.set_viewport_width(8);
        press(&mut ed, "<esc>%se|f<enter>");
        if insert {
            press(&mut ed, "i");
        }
        assert_eq!(ed.cursor_offset(), 4);
        press(&mut ed, "<up>");
        assert_eq!(ed.cursor_offset(), 4);
        assert_eq!(
            ed.selection_snapshot()
                .iter()
                .map(|range| range.2)
                .collect::<Vec<_>>(),
            [0, 4]
        );
        press(&mut ed, "<down>");
        assert_eq!(ed.cursor_offset(), 10);
        press(&mut ed, "<down>");
        assert_eq!(ed.cursor_offset(), 16);
    }
}

#[test]
fn select_regex_only_matches_inside_existing_ranges_and_keeps_mode() {
    let ed = check(
        "a1 b2 c3",
        "<esc>ggvlls\\d<enter>",
        "a1 b2 c3",
        (0, 1),
        Mode::Select,
        Some("1"),
    );
    assert_eq!(ed.selection_snapshot().len(), 1);
    let ed = check(
        "a1 b2",
        "<esc>ggs\\d<enter>",
        "a1 b2",
        (0, 0),
        Mode::Normal,
        Some("a"),
    );
    assert_eq!(ed.selection_snapshot().len(), 1);
}

#[test]
fn regex_prompt_previews_aborts_and_restores_on_invalid_input() {
    let mut ed = Editor::new("a1 b22 c333");
    press(&mut ed, "<esc>%s\\d");
    assert_eq!(ed.selection_snapshot().len(), 6);
    press(&mut ed, "+");
    assert_eq!(ed.selection_snapshot().len(), 3);
    assert_eq!(ed.selection_text().as_deref(), Some("1"));
    press(&mut ed, "<esc>");
    assert_eq!(ed.selection_text().as_deref(), Some("a1 b22 c333"));
    assert!(ed.prompt().is_none());

    // Invalid input restores the snapshot on submit.
    let ed = check(
        "one two",
        "<esc>%s[<enter>",
        "one two",
        (0, 7),
        Mode::Normal,
        Some("one two"),
    );
    assert!(ed.prompt().is_none());
    // A validated pattern becomes the search pattern.
    check(
        "a1 b22",
        "<esc>%s\\d+<enter>n",
        "a1 b22",
        (0, 5),
        Mode::Normal,
        Some("22"),
    );
}

#[test]
fn regex_selection_and_search_share_unicode_smart_case_and_anchors() {
    for (pattern, starts) in [
        ("é", vec![0, 2, 4, 6]),
        ("É", vec![0, 4]),
        ("^É$", vec![0, 4]),
    ] {
        let mut ed = Editor::new("É\né\nÉ\né\n");
        press(&mut ed, "<esc>%");
        ed.select_regex(pattern);
        assert_eq!(
            ed.selection_snapshot()
                .iter()
                .map(|range| range.0.min(range.1))
                .collect::<Vec<_>>(),
            starts,
            "select {pattern}"
        );
        ed.search = Some(pattern.into());
        ed.set_sel(helix_core::Selection::point(ed.input_end()));
        for &start in starts.iter().cycle().take(starts.len() + 1) {
            ed.search(Direction::Forward);
            assert_eq!(
                ed.selection_snapshot()[0]
                    .0
                    .min(ed.selection_snapshot()[0].1),
                start,
                "next {pattern}"
            );
        }
        for &start in starts.iter().rev() {
            ed.search(Direction::Backward);
            assert_eq!(
                ed.selection_snapshot()[0]
                    .0
                    .min(ed.selection_snapshot()[0].1),
                start,
                "previous {pattern}"
            );
        }
    }
}

#[test]
fn empty_and_invalid_regex_patterns_keep_their_caller_specific_behavior() {
    let mut ed = Editor::new("one two");
    press(&mut ed, "<esc>%");
    let selection = ed.selection_snapshot();
    for pattern in ["", "["] {
        ed.select_regex(pattern);
        assert_eq!(ed.selection_snapshot(), selection);
    }
    ed.search = Some("[".into());
    for direction in [Direction::Forward, Direction::Backward] {
        ed.search(direction);
        assert_eq!(ed.selection_snapshot(), selection);
    }
    // Unlike select_regex, search accepts an empty regex. Its zero-width
    // match at byte zero is ignored; a later one becomes a block selection.
    ed.set_sel(helix_core::Selection::point(0));
    ed.search = Some(String::new());
    ed.search(Direction::Forward);
    assert_eq!(ed.selection_text().as_deref(), Some("n"));
    ed.set_sel(helix_core::Selection::point(0));
    let selection = ed.selection_snapshot();
    ed.search(Direction::Backward);
    assert_eq!(ed.selection_snapshot(), selection);
}

#[test]
fn search_previous_keeps_regex_word_boundary_context() {
    // Searching a truncated string would falsely give the f in food a \b
    // suffix at the slice end. Helix regex_input_at_bytes preserves context.
    check(
        "f food f",
        "<esc>gg*lllN",
        "f food f",
        (0, 0),
        Mode::Normal,
        Some("f"),
    );
}

#[test]
fn star_uses_the_selected_character_not_implicitly_the_whole_word() {
    check(
        "foo bar fox",
        "<esc>gg*n",
        "foo bar fox",
        (0, 8),
        Mode::Normal,
        Some("f"),
    );
}

#[test]
fn select_search_adds_a_range_normal_search_replaces_primary() {
    let ed = check(
        "foo bar foo",
        "<esc>ggmiw*vn",
        "foo bar foo",
        (0, 10),
        Mode::Select,
        Some("foo"),
    );
    assert_eq!(ed.selection_snapshot().len(), 2);
    let ed = check(
        "foo bar foo",
        "<esc>ggmiw*n",
        "foo bar foo",
        (0, 10),
        Mode::Normal,
        Some("foo"),
    );
    assert_eq!(ed.selection_snapshot().len(), 1);
}

#[test]
fn search_handles_unicode_byte_offsets_and_backwards_selections() {
    check(
        "é foo é foo",
        "<esc>ggmiw*nN",
        "é foo é foo",
        (0, 0),
        Mode::Normal,
        Some("é"),
    );
    check(
        "foo bar foo",
        "<esc>ggllvhh*<esc>n",
        "foo bar foo",
        (0, 8),
        Mode::Normal,
        Some("foo"),
    );
}

#[test]
fn yank_includes_selected_line_endings_and_joins_multiple_ranges() {
    let mut ed = Editor::new("a1 b22");
    assert_eq!(
        press(&mut ed, "<esc>%s\\d+<enter>y").last(),
        Some(&Outcome::Yank("1\n22".into()))
    );
    let mut ed = Editor::new("one");
    assert_eq!(
        press(&mut ed, "<esc>ggxy").last(),
        Some(&Outcome::Yank("one\n".into()))
    );
}

#[test]
fn replace_handles_multiscalar_graphemes_and_exits_select() {
    check(
        "e\u{301}🙂表",
        "<esc>ggvllrX",
        "XXX",
        (0, 2),
        Mode::Normal,
        Some("XXX"),
    );
    check(
        "abc",
        "<esc>ggvlr表",
        "表表c",
        (0, 1),
        Mode::Normal,
        Some("表表"),
    );
}

#[test]
fn open_normalizes_indentation_using_helix_fallback_levels() {
    check(
        "   one\ntwo",
        "<esc>ggoX",
        "   one\n  X\ntwo",
        (1, 3),
        Mode::Insert,
        None,
    );
    check(
        "\tone\ntwo",
        "<esc>ggOX",
        "    X\n\tone\ntwo",
        (0, 5),
        Mode::Insert,
        None,
    );
}

#[test]
fn insert_newline_inherits_indent_and_trims_trailing_whitespace() {
    check(
        "  one  ",
        "<s-enter>X",
        "  one\n  X",
        (1, 3),
        Mode::Insert,
        None,
    );
    check("  ", "<c-j>X", "\n  X", (1, 3), Mode::Insert, None);
}

#[test]
fn newline_and_open_share_tab_aware_fallback_indentation() {
    for (prefix, indentation) in [
        ("", ""),
        (" ", ""),
        ("   ", "  "),
        ("\t", "    "),
        (" \t ", "    "),
        ("\t   ", "      "),
        ("\t\t ", "        "),
    ] {
        let text = format!("{prefix}one");
        let expected = format!("{text}\n{indentation}X");
        for keys in ["<s-enter>X", "<esc>ggoX"] {
            let mut ed = Editor::new(&text);
            press(&mut ed, keys);
            assert_eq!(ed.text(), expected, "prefix {prefix:?}, keys {keys}");
            assert_eq!(ed.cursor(), (1, indentation.len() + 1));
        }
        let mut ed = Editor::new(&text);
        press(&mut ed, "<esc>ggOX");
        assert_eq!(ed.text(), format!("{indentation}X\n{text}"));
        assert_eq!(ed.cursor(), (0, indentation.len() + 1));
    }
}

#[test]
fn leaving_a_new_blank_line_removes_automatic_indent() {
    check(
        "  one\ntwo",
        "<esc>ggo<esc>",
        "  one\n\ntwo",
        (1, 0),
        Mode::Normal,
        Some("\n"),
    );
}

#[test]
fn backspace_deletes_an_indent_level_or_a_complete_grapheme() {
    check("    ", "<bs>", "  ", (0, 2), Mode::Insert, None);
    check("a e\u{301}", "<bs>", "a ", (0, 2), Mode::Insert, None);
    check("a\n", "<bs>", "a", (0, 1), Mode::Insert, None);
}

#[test]
fn forward_delete_preserves_an_appended_selection() {
    check(
        "abcd",
        "<esc>ggva<del><esc>",
        "acd",
        (0, 0),
        Mode::Normal,
        Some("a"),
    );
}

#[test]
fn external_editor_result_is_separately_undoable_and_cancels_prompts() {
    let mut ed = Editor::new("");
    press(&mut ed, "draft");
    ed.set_text("edited");
    press(&mut ed, "<esc>u");
    assert_eq!(ed.text(), "draft");
    press(&mut ed, "u");
    assert_eq!(ed.text(), "");
    press(&mut ed, "U");
    press(&mut ed, "%sra");
    assert!(ed.prompt().is_some());
    ed.set_text("recalled");
    assert!(ed.prompt().is_none());
    assert!(ed.labels().is_none());
}

#[test]
fn clear_resets_append_state_and_retains_literal_trailing_newlines() {
    let mut ed = Editor::new("abc");
    press(&mut ed, "<esc>gga");
    ed.set_text("");
    assert_eq!(ed.mode(), Mode::Insert);
    press(&mut ed, "x<esc>");
    assert_eq!(ed.cursor(), (0, 1));
    ed.set_text("a\n\n");
    assert_eq!(ed.text(), "a\n\n");
    assert_eq!(ed.cursor(), (2, 0));
}

#[test]
fn unclaimed_keys_fall_through_without_mutating_text() {
    for keys in ["<c-c>", "<a-x>"] {
        let mut ed = Editor::new("draft");
        assert_eq!(press(&mut ed, keys), [Outcome::Ignored]);
        assert_eq!(ed.text(), "draft");
    }
    let mut ed = Editor::new("draft");
    press(&mut ed, "<esc>");
    assert_eq!(ed.handle_key(key(KeyCode::Tab)), Outcome::Ignored);
    assert_eq!(press(&mut ed, " "), [Outcome::Ignored]);
}

#[test]
fn external_editor_cancels_a_regex_preview_and_restores_selection() {
    let mut ed = Editor::new("foo bar");
    press(&mut ed, "<esc>%sfoo");
    assert_eq!(ed.selection_text().as_deref(), Some("foo"));
    assert_eq!(press(&mut ed, "<c-g>"), [Outcome::ExternalEditor]);
    assert_eq!(ed.selection_text().as_deref(), Some("foo bar"));
    assert!(ed.prompt().is_none());
}

#[test]
fn editor_selection_offsets_are_scalar_and_keep_the_primary_internal() {
    let mut ed = Editor::new("é🙂e\u{301}");
    press(&mut ed, "<esc>ggvll");
    let ranges = ed.selection_snapshot();
    assert_eq!(ranges, [(0, 4, 2)]);
    assert_eq!(ed.sel.primary_index(), 0);
    ed.set_text("");
    assert_eq!(ranges[0].1, 4);
    assert_eq!(
        ed.selection_snapshot()[0]
            .0
            .max(ed.selection_snapshot()[0].1),
        0
    );
}

#[test]
fn review_cr_and_crlf_are_preserved_and_forward_delete_at_eof_is_a_noop() {
    for text in ["a\r", "\r", "a\r\r", "a\r\n", "a\r\nb\r", "a\n", "a\r\n\n"] {
        let mut ed = Editor::new(text);
        assert_eq!(ed.text(), text);
        press(&mut ed, "<del>");
        assert_eq!(ed.text(), text, "Delete at EOF of {text:?}");
        assert_eq!(ed.cursor_offset(), text.chars().count());
    }
}

#[test]
fn review_cr_and_crlf_grapheme_edits_and_history_are_exact() {
    for ending in ["\r", "\r\n"] {
        for deletion in ["<bs>", "<left><del>"] {
            let original = format!("a{ending}");
            let mut ed = Editor::new(&original);
            press(&mut ed, deletion);
            assert_eq!(ed.text(), "a");
            press(&mut ed, "<esc>u");
            assert_eq!(ed.text(), original);
            press(&mut ed, "U");
            assert_eq!(ed.text(), "a");
        }
    }

    let mut ed = Editor::new("a");
    press(&mut ed, "\r<del>\n<del>");
    assert_eq!(ed.text(), "a\r\n");
    assert_eq!(ed.cursor_offset(), 3);
    press(&mut ed, "<esc>u");
    assert_eq!(ed.text(), "a");
    press(&mut ed, "U");
    assert_eq!(ed.text(), "a\r\n");

    for text in ["a\r", "a\r\n", "a\n"] {
        ed.set_text(text);
        assert_eq!(ed.text(), text);
        press(&mut ed, "u");
        assert_eq!(ed.text(), "a\r\n");
    }
}

#[test]
fn review_deleting_the_private_terminator_does_not_consume_user_line_endings() {
    for text in ["a\r", "a\r\n", "a\n", "a\n\n"] {
        let mut ed = Editor::new(text);
        press(&mut ed, "<esc>d");
        assert_eq!(ed.text(), text);
    }
}

#[test]
fn review_empty_unindent_does_not_steal_undo_or_replace_redo() {
    check(
        "abc",
        "<esc>ggd<lt>u",
        "abc",
        (0, 0),
        Mode::Normal,
        Some("a"),
    );
    check(
        "abc",
        "<esc>ggdu<lt>U",
        "bc",
        (0, 0),
        Mode::Normal,
        Some("b"),
    );
}

#[test]
fn review_empty_insert_deletes_and_net_zero_groups_do_not_steal_undo_or_redo() {
    let mut ed = Editor::new("a");
    press(&mut ed, "X<esc>i<del><esc>u");
    assert_eq!(ed.text(), "a");
    press(&mut ed, "iY<bs><esc>U");
    assert_eq!(ed.text(), "aX");
}

#[test]
fn review_append_redo_restores_the_final_escape_selection() {
    let mut ed = Editor::new("abc");
    press(&mut ed, "<esc>ggaX<esc>");
    let selection = ed.selection_snapshot();
    assert_eq!(ed.selection_text().as_deref(), Some("aX"));
    assert_eq!(ed.cursor_offset(), 1);
    press(&mut ed, "uU");
    assert_eq!(ed.text(), "aXbc");
    assert_eq!(ed.selection_snapshot(), selection);
    assert_eq!(ed.cursor_offset(), 1);
    press(&mut ed, "d");
    assert_eq!(ed.text(), "bc");
}

#[test]
fn review_movement_cannot_insert_beyond_the_visible_end_in_any_mode() {
    for text in ["", "a", "a\r", "a\r\n", "a\n"] {
        for prefix in ["", "<esc>", "<esc>v"] {
            for movement in ["<right>", "<down>", "<right><right><down>"] {
                let mut ed = Editor::new(text);
                press(&mut ed, prefix);
                press(&mut ed, movement);
                assert_eq!(ed.cursor_offset(), text.chars().count());
                assert!(
                    ed.sel
                        .iter()
                        .all(|r| r.cursor(ed.doc.slice(..)) <= ed.input_end())
                );
                if ed.mode() != Mode::Insert {
                    press(&mut ed, "i");
                }
                press(&mut ed, "X");
                assert_eq!(ed.text(), format!("{text}X"), "{prefix}{movement}");
            }
        }
        let mut ed = Editor::new(text);
        press(&mut ed, "<esc>aX");
        assert_eq!(ed.text(), format!("{text}X"));
    }
}

#[test]
fn supported_keys_preserve_internal_selection_invariants() {
    use helix_core::graphemes::ensure_grapheme_boundary_prev;
    for text in [
        "",
        "a",
        "one\ntwo\n",
        "🙂 e\u{301} 表",
        "a\r\nb",
        "a\r",
        "a\r\n",
        "\r",
        "\t a",
    ] {
        for keys in [
            "<esc>ggwedeudU",
            "<esc>%r表u",
            "<esc>ggCia<del><bs><esc>",
            "<esc>ggvllc🙂<esc>uU",
            "<esc>ggx>u<lt>u",
            "<esc>gggwzz",
            "<esc>%s.<enter>cX<esc>u",
            "<del><left><del><esc>uU",
            "<right><down>X<esc>uU",
            "<esc>%aX<esc>uU",
        ] {
            let mut ed = Editor::new(text);
            for key in parse(keys) {
                ed.handle_key(key);
                let doc = ed.doc.slice(..);
                let mut previous_end = 0;
                for r in ed.sel.iter() {
                    assert!(r.from() >= previous_end);
                    assert!(r.to() <= doc.len_chars());
                    assert_eq!(ensure_grapheme_boundary_prev(doc, r.from()), r.from());
                    assert_eq!(ensure_grapheme_boundary_prev(doc, r.to()), r.to());
                    assert!(!r.is_empty());
                    assert!(r.cursor(doc) <= ed.input_end());
                    previous_end = r.to();
                }
                assert_eq!(doc.slice(ed.input_end()..), super::SENTINEL);
                assert!(ed.text().chars().count() >= ed.cursor_offset());
            }
        }
    }
}

#[test]
fn replace_puts_the_cursor_after_the_inserted_text_and_is_undoable() {
    let mut ed = Editor::new("see @sr and more");
    ed.replace(4, 7, "@src/", 5);
    assert_eq!(ed.text(), "see @src/ and more");
    assert_eq!(ed.cursor_offset(), 9);
    press(&mut ed, "x");
    assert_eq!(ed.text(), "see @src/x and more");
    press(&mut ed, "<esc>uu");
    assert_eq!(ed.text(), "see @sr and more");
    ed.replace(4, 7, "@\"a b/\"", 6);
    assert_eq!(ed.cursor_offset(), 10, "inside the closing quote");
}
