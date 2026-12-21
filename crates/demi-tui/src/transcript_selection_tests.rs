use super::*;
use crossterm::event::MouseButton::Left;
use demi_protocol::ids::AgentId;
use demi_render::model::{Item, ItemBody, Tool, ToolKind, ToolOut, ToolStatus};
use std::cell::RefCell;
use std::rc::Rc;

#[derive(Clone, Default)]
struct FakeClipboard {
    copied: Rc<RefCell<Vec<String>>>,
    fail: bool,
}
impl TextClipboard for FakeClipboard {
    fn set_text(&mut self, text: String) -> Result<(), String> {
        if self.fail {
            return Err("no display".into());
        }
        self.copied.borrow_mut().push(text);
        Ok(())
    }
}
fn fixture(body: ItemBody) -> (App, FakeClipboard) {
    let clipboard = FakeClipboard::default();
    let mut app = app();
    app.focus = Focus::Transcript;
    app.clipboard = Some(Box::new(clipboard.clone()));
    app.transcript.view = TranscriptView::new(vec![Item {
        id: 0,
        rev: 0,
        body,
    }]);
    (app, clipboard)
}
fn text_fixture(text: &str) -> (App, FakeClipboard) {
    fixture(ItemBody::User(text.to_owned()))
}
fn position(app: &App, row: usize, column: usize) -> (u16, u16) {
    (
        app.hit_rects.transcript_inner.x + column as u16,
        app.hit_rects.transcript_inner.y + row as u16,
    )
}
fn press(app: &mut App, row: usize, column: usize) {
    let (x, y) = position(app, row, column);
    app.mouse(MouseEventKind::Down(Left), x, y);
}
fn release(app: &mut App, row: usize, column: usize, now: Instant) {
    let (x, y) = position(app, row, column);
    assert!(app.drag_mouse(MouseEventKind::Up(Left), x, y, now));
}

#[test]
fn drag_copies_on_release_in_both_directions_and_toast_expires_at_two_seconds() {
    let text = "alpha beta gamma delta ".repeat(4) + "\n\nnext 界e\u{301}👩‍💻";
    for width in [60, 120] {
        for reverse in [false, true] {
            let (mut app, clipboard) = text_fixture(&text);
            let initial = screen(&mut app, width, 20);
            let rows: Vec<_> = app.transcript.view.visible_copy_rows(100).collect();
            let end = (
                rows.len() - 1,
                rows.last().unwrap().cells.last().unwrap().columns.start,
            );
            let (start, end) = if reverse {
                (end, (0, 0))
            } else {
                ((0, 0), end)
            };
            press(&mut app, start.0, start.1);
            let (x, y) = position(&app, end.0, end.1);
            app.mouse(MouseEventKind::Drag(Left), x, y);
            assert!(
                clipboard.copied.borrow().is_empty(),
                "no copy before release"
            );
            screen(&mut app, width, 20); // highlighted redraw must not reflow or invalidate
            let now = Instant::now();
            release(&mut app, end.0, end.1, now);
            assert_eq!(&*clipboard.copied.borrow(), std::slice::from_ref(&text));
            assert!(app.transcript_drag.is_none());
            let inner = app.hit_rects.transcript_inner;
            let rendered = screen(&mut app, width, 20);
            let row = rendered.lines().nth(inner.y as usize).unwrap();
            assert_eq!(
                row.chars()
                    .skip(inner.right() as usize - 7)
                    .take(7)
                    .collect::<String>(),
                "Copied!"
            );
            assert!(!app.expire_copy_toast(now + Duration::from_millis(1999)));
            assert!(app.expire_copy_toast(now + Duration::from_secs(2)));
            assert!(!app.expire_copy_toast(now + Duration::from_secs(3)));
            assert_eq!(screen(&mut app, width, 20), initial);
        }
    }
}

#[test]
fn insert_text_selection_leaves_the_same_draft_cursor_and_recipient_in_place() {
    let (mut app, clipboard) = text_fixture("alpha beta\nsecond");
    app.key(key('i'));
    app.paste("draft tail");
    for _ in 0..4 {
        app.key(code(CrosstermKeyCode::Left));
    }
    screen(&mut app, 54, 28);
    let selected = app.selected.clone();
    let revision = app.editor_revision;
    let origin = position(&app, 0, 0);
    let input = app.hit_rects.input_rect;
    for (kind, (x, y)) in [
        (MouseEventKind::Down(Left), origin),
        (MouseEventKind::Drag(Left), position(&app, 0, 5)),
        (MouseEventKind::Drag(Left), (input.x, input.y)),
        (MouseEventKind::Up(Left), (input.x, input.y)),
    ] {
        app.mouse(kind, x, y);
        screen(&mut app, 54, 28);
        assert_eq!(app.focus, Focus::Input, "{kind:?}");
        assert!(app.editor.is_inserting());
        assert_eq!(app.editor.cursor_offset(), 6);
        assert_eq!(app.editor.text(), "draft tail");
        assert_eq!(app.editor_revision, revision);
        assert_eq!(app.editor_agent, selected);
        assert_eq!(app.selected, selected);
    }
    assert_eq!(&*clipboard.copied.borrow(), &["alpha beta\nsecond"]);
    app.key(key('!'));
    app.paste("pasted ");
    assert_eq!(app.editor.text(), "draft !pasted tail");
}

#[test]
fn insert_text_click_transfers_focus_only_without_cell_movement() {
    for moved_into_gutter in [false, true] {
        let (mut app, clipboard) = text_fixture("alpha beta");
        app.key(key('i'));
        screen(&mut app, 54, 28);
        let (x, y) = position(&app, 0, 0);
        app.mouse(MouseEventKind::Down(Left), x, y);
        assert_eq!(app.focus, Focus::Input);
        if moved_into_gutter {
            // This motion clamps to exactly the starting text cell. Returning
            // to the original position must not turn the drag into a click.
            app.mouse(MouseEventKind::Drag(Left), x - 1, y);
        }
        app.mouse(MouseEventKind::Up(Left), x, y);
        if moved_into_gutter {
            assert_eq!(app.focus, Focus::Input);
            assert_eq!(&*clipboard.copied.borrow(), &["a"]);
        } else {
            assert_eq!(app.focus, Focus::Transcript);
            assert!(clipboard.copied.borrow().is_empty());
        }
    }
}

#[test]
fn only_selectable_text_from_a_focused_insert_composer_defers_focus() {
    for (focus, escape, column, copies) in [
        (Focus::Input, true, 0, true),
        (Focus::Transcript, false, 0, true),
        (Focus::Input, false, 40, false),
    ] {
        let (mut app, clipboard) = text_fixture("alpha beta");
        app.key(key('i'));
        if escape {
            app.key(code(CrosstermKeyCode::Esc));
        }
        app.focus = focus;
        screen(&mut app, 54, 28);
        let (x, y) = position(&app, 0, column);
        app.mouse(MouseEventKind::Down(Left), x, y);
        assert_eq!(app.focus, Focus::Transcript);
        app.mouse(MouseEventKind::Drag(Left), x + 4, y);
        app.mouse(MouseEventKind::Up(Left), x + 4, y);
        assert_eq!(app.focus, Focus::Transcript);
        assert_eq!(app.editor.is_inserting(), !escape);
        assert_eq!(clipboard.copied.borrow().len(), usize::from(copies));
    }
}

#[test]
fn unicode_endpoint_cells_copy_whole_graphemes_without_ctrl_c() {
    let (mut app, clipboard) = text_fixture("A界e\u{301}👩‍💻Z");
    screen(&mut app, 60, 15);
    press(&mut app, 0, 2); // second cell of 界
    app.key(KeyEvent::new_with_kind(
        CrosstermKeyCode::Char('x'),
        KeyModifiers::NONE,
        KeyEventKind::Release,
    ));
    assert!(
        app.transcript_drag.is_some(),
        "ignored keyboard releases cannot cancel selection"
    );
    release(&mut app, 0, 5, Instant::now()); // second cell of emoji
    assert_eq!(&*clipboard.copied.borrow(), &["界e\u{301}👩‍💻"]);
    app.copied_until = None;
    press(&mut app, 0, 5);
    release(&mut app, 0, 2, Instant::now());
    assert_eq!(clipboard.copied.borrow().last().unwrap(), "界e\u{301}👩‍💻");
}

#[test]
fn edge_drags_clamp_but_gutters_and_padding_do_not_start_selection() {
    let (mut app, clipboard) = text_fixture("first\nsecond");
    screen(&mut app, 60, 15);
    let rect = app.hit_rects.transcript_inner;
    app.mouse(MouseEventKind::Down(Left), rect.x - 1, rect.y);
    app.mouse(MouseEventKind::Up(Left), rect.right(), rect.bottom());
    assert!(clipboard.copied.borrow().is_empty());
    press(&mut app, 0, 40); // blank terminal fill is not text
    app.mouse(MouseEventKind::Up(Left), 0, 0);
    assert!(clipboard.copied.borrow().is_empty());
    press(&mut app, 0, 0);
    app.mouse(MouseEventKind::Drag(Left), u16::MAX, u16::MAX);
    app.mouse(MouseEventKind::Up(Left), u16::MAX, u16::MAX);
    assert_eq!(&*clipboard.copied.borrow(), &["first\nsecond"]);
    assert_eq!(
        app.focus,
        Focus::Transcript,
        "release cannot click the input/tree"
    );
    app.copied_until = None;
    press(&mut app, 1, 5);
    app.mouse(MouseEventKind::Drag(Left), 0, 0);
    app.mouse(MouseEventKind::Up(Left), 0, 0);
    assert_eq!(clipboard.copied.borrow().last().unwrap(), "first\nsecond");
}

#[test]
fn click_toggles_tools_but_drag_does_not_and_expanded_output_has_no_gutters() {
    let (mut app, clipboard) = fixture(ItemBody::Tool(Tool {
        name: "bash".into(),
        kind: ToolKind::Execute,
        params: "cmd".into(),
        status: ToolStatus::Done,
        summary: None,
        output: vec![ToolOut::Text("first output\nsecond output".into())],
    }));
    app.transcript.agent = app.selected.clone();
    app.chat.all_activity = true;
    screen(&mut app, 60, 16);
    press(&mut app, 0, 3);
    assert!(!app.transcript.view.expanded.contains(&0));
    release(&mut app, 0, 3, Instant::now());
    assert!(app.transcript.view.expanded.contains(&0));
    assert!(clipboard.copied.borrow().is_empty());
    screen(&mut app, 60, 16);
    press(&mut app, 1, 4);
    release(&mut app, 2, 16, Instant::now());
    assert_eq!(
        &*clipboard.copied.borrow(),
        &["first output\nsecond output"]
    );
    assert!(
        app.transcript.view.expanded.contains(&0),
        "drag must not collapse its source"
    );
}

#[test]
fn correspondence_drag_copies_wrapped_markdown_without_heading_or_rail() {
    let prose = "A **first line** for reading and copying from the terminal.\n\n[Second paragraph](#sample)";
    let display =
        "A first line for reading and copying from the terminal.\n\nSecond paragraph (#sample)";
    let (mut app, clipboard) = fixture(ItemBody::AgentMail {
        sender: AgentId("agent-display-id".into()),
        name: "A wide sender name that wraps across the transcript".into(),
        markdown: prose.into(),
    });
    app.transcript.agent = app.selected.clone();
    screen(&mut app, 40, 22);
    let rows: Vec<_> = app.transcript.view.visible_copy_rows(22).collect();
    let first_body = rows.iter().position(|r| !r.cells.is_empty()).unwrap();
    assert!(first_body > 1, "fixture should wrap the heading");
    let last_body = rows.iter().rposition(|r| !r.cells.is_empty()).unwrap();
    let last_col = rows[last_body].cells.last().unwrap().columns.start;
    assert!(!rows[first_body].contains(0) && !rows[first_body].contains(1));
    assert!(rows[first_body].contains(2));
    // A drag across the heading and rail carries logical text, not UI or
    // extra newlines from soft wraps. The Markdown link remains display text,
    // not an authority-bearing route to Topics or Updates.
    press(&mut app, last_body, last_col);
    release(&mut app, 0, 0, Instant::now());
    assert_eq!(&*clipboard.copied.borrow(), &[display]);
    assert!(app.transcript.view.general_link(0).is_none());
    assert_eq!(app.transcript.view.local_message_fold(0), Some(false));
}

#[test]
fn reviewed_table_drag_copies_logical_cell_without_border_highlighting() {
    let (mut app, clipboard) = fixture(ItemBody::Assistant(
        "| head |\n| --- |\n| alpha beta gamma delta |".into(),
    ));
    let mut terminal = Terminal::new(TestBackend::new(14, 20)).unwrap();
    terminal.draw(|f| app.draw_transcript(f, f.area())).unwrap();
    let plain: Vec<String> = app
        .transcript
        .view
        .visible(20)
        .iter()
        .map(|line| line.spans.iter().map(|s| s.content.as_ref()).collect())
        .collect();
    let start = plain.iter().position(|s| s.contains("alpha")).unwrap();
    let end = plain.iter().rposition(|s| s.contains("delta")).unwrap();
    press(&mut app, start, 2);
    let (x, y) = position(&app, end, 6);
    app.mouse(MouseEventKind::Drag(Left), x, y);
    terminal.draw(|f| app.draw_transcript(f, f.area())).unwrap();
    let rect = app.hit_rects.transcript_inner;
    assert!(
        !terminal.backend().buffer()[(rect.x, rect.y + start as u16)]
            .modifier
            .contains(Modifier::REVERSED)
    );
    assert!(
        terminal.backend().buffer()[(rect.x + 2, rect.y + start as u16)]
            .modifier
            .contains(Modifier::REVERSED)
    );
    release(&mut app, end, 6, Instant::now());
    assert_eq!(&*clipboard.copied.borrow(), &["alpha beta gamma delta"]);
}

#[test]
fn clipboard_failure_is_nonfatal_and_never_shows_success() {
    let (mut app, _) = text_fixture("hello world");
    app.clipboard = Some(Box::new(FakeClipboard {
        fail: true,
        ..FakeClipboard::default()
    }));
    screen(&mut app, 60, 15);
    press(&mut app, 0, 0);
    release(&mut app, 0, 4, Instant::now());
    assert_eq!(app.notice_text(), "Clipboard unavailable: no display");
    assert!(app.copied_until.is_none());
    assert!(!screen(&mut app, 60, 15).contains("Copied!"));
    app.key(key('i'));
    app.paste("draft still works");
    assert_eq!(app.editor.text(), "draft still works");
}

#[test]
fn overlay_opening_mid_drag_owns_input_until_it_closes() {
    let (mut app, clipboard) = text_fixture("hello world");
    app.key(key('i'));
    app.paste("draft");
    screen(&mut app, 54, 28);
    press(&mut app, 0, 0);
    let (x, y) = position(&app, 0, 4);
    app.mouse(MouseEventKind::Drag(Left), x, y);
    app.help = true;
    screen(&mut app, 54, 28);
    app.mouse(MouseEventKind::Up(Left), x, y);
    app.key(key('x'));
    app.paste("not for the composer");
    assert!(clipboard.copied.borrow().is_empty());
    assert!(app.transcript_drag.is_none());
    assert_eq!(app.editor.text(), "draft");
    app.key(code(CrosstermKeyCode::Esc));
    assert_eq!(app.focus, Focus::Input);
    assert!(app.editor.is_inserting());
    app.paste(" continues");
    assert_eq!(app.editor.text(), "draft continues");
}

#[test]
fn modal_navigation_scroll_reflow_and_stream_changes_cancel_pending_drags() {
    for change in 0..7 {
        let (mut app, clipboard) = text_fixture("hello world\nsecond");
        screen(&mut app, 60, 15);
        press(&mut app, 0, 0);
        match change {
            0 => {
                app.key(key('?'));
            }
            1 => {
                app.transcript.view.scroll = 1;
            }
            2 => {
                screen(&mut app, 50, 15);
            }
            3 => {
                app.transcript.view.items[0].body = ItemBody::User("changed".into());
                app.transcript.view.items[0].rev += 1;
                screen(&mut app, 60, 15);
            }
            4 => {
                app.paste("irrelevant");
            }
            5 => {
                app.selected = Some("agent-b".into());
            }
            _ => {
                app.mouse(
                    MouseEventKind::ScrollUp,
                    app.hit_rects.transcript_inner.x,
                    app.hit_rects.transcript_inner.y,
                );
            }
        }
        let (x, y) = position(&app, 0, 4);
        app.mouse(MouseEventKind::Up(Left), x, y);
        assert!(clipboard.copied.borrow().is_empty(), "change {change}");
        assert!(app.transcript_drag.is_none());
    }
}
