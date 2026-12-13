use super::*;
use crossterm::event::KeyModifiers;
use ratatui::{Terminal, backend::TestBackend};
use serde_json::json;

fn app() -> App {
    let mut app = App::default();
    for id in ["atlas", "beacon"] {
        app.agents.push(serde_json::from_value(json!({"id":id,"name":id,"role":"worker","depth":0,"harness":"pi","cwd":"/unused","lifecycle":{"state":"running"},"status":"idle","openRequests":0})).unwrap());
    }
    app.focus = crate::app::Focus::Input;
    app.selected = Some("atlas".into());
    app.editor_agent = app.selected.clone();
    app
}

fn press(app: &mut App, code: KeyCode) {
    assert!(app.key(KeyEvent::new(code, KeyModifiers::NONE)).is_none());
}

fn paint(app: &mut App, w: u16, h: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
    terminal
        .draw(|f| app.draw_panel(f, Rect::new(0, h, w, 0), 0))
        .unwrap();
    terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(|cell| cell.symbol())
        .collect()
}

#[test]
fn shelf_shows_both_unsent_slots_and_never_overwrites_either() {
    for width in [40, 54, 80, 120] {
        let mut app = app();
        app.editor.set_text("saved — before");
        app.stash_current_prompt();
        app.editor.set_text("unsent — now");
        app.open_stash_panel();
        let frame = paint(&mut app, width, 12);
        for expected in [
            "Drafts / atlas",
            "Current prompt",
            "unsent — now",
            "Stashed · this TUI only",
            "saved — before",
            "Both kept",
        ] {
            assert!(
                frame.contains(expected),
                "{expected:?} missing in {width} columns: {frame}"
            );
        }
        assert!(!frame.contains("Enter:"));
        assert!(app.panel_paste("must not replace a draft"));
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Esc);
        assert!(!app.panels.active());
        assert_eq!(app.editor.text(), "unsent — now");
        assert_eq!(app.current_prompt_stash().unwrap().text(), "saved — before");
        assert!(app.pending.is_none() && app.send_wait.is_none());
    }
}

#[test]
fn stash_and_restore_are_explicit_visible_local_actions() {
    let mut app = app();
    app.editor.set_text("unsent\nnotes  ");
    app.open_stash_panel();
    press(&mut app, KeyCode::Enter); // before rendering an action
    assert!(app.current_prompt_stash().is_none());
    assert!(paint(&mut app, 40, 9).contains("Enter: Stash prompt"));
    press(&mut app, KeyCode::Enter);
    assert!(!app.panels.active());
    assert_eq!(app.editor.text(), "");
    assert_eq!(
        app.current_prompt_stash().unwrap().text(),
        "unsent\nnotes  "
    );
    app.open_stash_panel();
    assert!(paint(&mut app, 54, 12).contains("Enter: Restore to editor"));
    app.panels.reset_review(); // resize invalidates the displayed action
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.editor.text(), "");
    assert!(!paint(&mut app, 40, 5).contains("Enter:"));
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.editor.text(), "");
    assert!(app.current_prompt_stash().is_some());
    paint(&mut app, 40, 9);
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.editor.text(), "unsent\nnotes  ");
    assert!(app.current_prompt_stash().is_none());
    assert!(app.panel_work().is_none());
}

#[test]
fn confirmed_draft_changes_and_new_recipient_invalidate_a_displayed_action() {
    let mut app = app();
    app.editor.set_text("a draft");
    app.open_stash_panel();
    assert!(paint(&mut app, 40, 9).contains("Enter: Stash"));
    app.editor_revision += 1;
    app.editor.set_text("different draft");
    press(&mut app, KeyCode::Enter);
    assert!(app.current_prompt_stash().is_none());
    assert_eq!(app.editor.text(), "different draft");
    paint(&mut app, 40, 9);
    app.selected = Some("beacon".into());
    press(&mut app, KeyCode::Enter);
    assert!(!app.panels.active());
    app.sync_editor_agent();
    assert_eq!(app.editor.text(), "");
    assert!(app.current_prompt_stash().is_none());
}

#[test]
fn pending_and_accepted_queue_input_do_not_become_stashed_drafts() {
    use crate::{app::Submission, worker::Receipt};
    use demi_protocol::daemon::{Disposition, SendMode};

    let mut app = app();
    app.editor.set_text("already submitted");
    app.open_stash_panel();
    assert!(paint(&mut app, 54, 12).contains("Enter: Stash"));
    let id = app.selected.clone().unwrap();
    let key = app.register_send(&Submission::new(
        id.clone(),
        app.editor.text(),
        SendMode::FollowUp,
        app.editor_revision,
    ));
    press(&mut app, KeyCode::Enter); // the previous, now-stale frame
    let waiting = paint(&mut app, 54, 12);
    assert!(waiting.contains("Awaiting send receipt"));
    assert!(!waiting.contains("Enter: Stash"));
    app.complete_receipt(Receipt::Sent {
        key,
        id,
        result: Ok(Disposition::Queued),
    });
    let settled = paint(&mut app, 54, 12);
    assert!(!settled.contains("already submitted"));
    assert!(app.current_prompt_stash().is_none());
    assert_eq!(app.editor.text(), "");
}

#[test]
fn long_slot_scrolls_without_mutating_either_draft() {
    let mut app = app();
    app.editor
        .set_text("1 first\n2 second\n3 third\n4 fourth\n5 fifth\n6 later\n7 last");
    app.stash_current_prompt();
    app.editor.set_text("current");
    app.open_stash_panel();
    let before = paint(&mut app, 40, 9);
    assert!(before.contains("1 first"));
    assert!(!before.contains("7 last"));
    press(&mut app, KeyCode::Tab);
    for _ in 0..7 {
        press(&mut app, KeyCode::Down);
    }
    let after = paint(&mut app, 40, 9);
    assert!(after.contains("7 last") && after.contains("current"));
    assert_eq!(app.editor.text(), "current");
    assert!(
        app.current_prompt_stash()
            .unwrap()
            .text()
            .starts_with("1 first\n")
    );
}
