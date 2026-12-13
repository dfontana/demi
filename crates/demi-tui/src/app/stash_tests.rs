use super::test_support::{app, connected_app};
use super::{
    App, Focus, InputOwner, OperationError, PendingPicker, PickerIntent, Submission, Work,
};
use crate::worker::{Feed, Receipt};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use demi_protocol::daemon::{Disposition, Notification, SendMode};

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn keys(app: &mut App, chars: &str) {
    for ch in chars.chars() {
        assert!(app.key(key(KeyCode::Char(ch))).is_none());
    }
}

fn normal_draft(app: &mut App, text: &str) {
    app.focus = Focus::Input;
    app.paste(text);
    app.key(key(KeyCode::Esc));
    assert!(app.editor.accepts_global_shortcuts());
}

fn submission(app: &App) -> Submission {
    Submission::new(
        app.selected.clone().unwrap(),
        app.editor.text(),
        SendMode::FollowUp,
        app.editor_revision,
    )
}

#[test]
fn stash_chord_alone_toggles_and_trailing_repeats_do_not_open_an_editor_prompt() {
    let mut app = app();
    let text = "unsent\nnotes  ";
    normal_draft(&mut app, text);
    app.key(key(KeyCode::Left));
    let caret = app.editor.cursor_offset();
    for (current, stashed) in [("", Some(text)), (text, None)] {
        keys(&mut app, " cs");
        assert_eq!(app.editor.text(), current);
        assert_eq!(app.current_prompt_stash().map(|p| p.text()), stashed);
        assert!(app.input_owner() == InputOwner::Pane);
        app.key(KeyEvent {
            kind: KeyEventKind::Repeat,
            ..key(KeyCode::Char('s'))
        });
        assert!(app.editor.accepts_global_shortcuts());
        assert!(app.pending.is_none() && app.send_wait.is_none());
    }
    assert_eq!(app.editor.cursor_offset(), caret);
}

#[test]
fn stash_chord_does_not_overwrite_either_draft_or_create_an_empty_stash() {
    let mut app = app();
    normal_draft(&mut app, "");
    keys(&mut app, " cs");
    assert_eq!(app.notice_text(), "Nothing to stash");
    assert!(!app.has_current_stash());
    app.editor.set_text("saved — before");
    keys(&mut app, " cs");
    app.editor.set_text("unsent — now");
    keys(&mut app, " cs");
    assert_eq!(app.editor.text(), "unsent — now");
    assert_eq!(app.current_prompt_stash().unwrap().text(), "saved — before");
    assert!(app.notice_text().starts_with("Both drafts kept"));
    assert!(app.input_owner() == InputOwner::Pane);
    assert!(app.pending.is_none());
}

#[test]
fn stash_suffix_is_consumed_if_the_draft_or_recipient_changed_mid_chord() {
    for drift in ["revision", "recipient", "round trip"] {
        let mut app = app();
        normal_draft(&mut app, "a draft");
        keys(&mut app, " c");
        if drift == "revision" {
            app.editor.set_text("new draft revision");
            app.editor_revision += 1;
        } else {
            app.selected = Some("agent-b".into());
            app.sync_editor_agent();
            app.editor.set_text("other recipient draft");
            if drift == "round trip" {
                app.selected = Some("agent-a".into());
                app.sync_editor_agent();
            }
        }
        let before = app.editor.text();
        let normal = app.editor.accepts_global_shortcuts();
        keys(&mut app, "s");
        assert_eq!(app.editor.accepts_global_shortcuts(), normal, "{drift}");
        assert_eq!(app.editor.text(), before, "{drift}");
        assert!(
            app.prompt_stashes.is_empty() && app.pending.is_none(),
            "{drift}"
        );
        assert!(app.notice_text().contains("changed"), "{drift}");
    }
}

#[test]
fn both_stash_paths_refuse_a_target_invalidated_by_a_pending_push() {
    for chord in [true, false] {
        let (mut app, feed) = connected_app();
        normal_draft(&mut app, "untouched draft");
        if chord {
            keys(&mut app, " c");
        }
        let mut row = app.agents[0].clone();
        row.name = "renamed before key".into();
        feed.send(Feed::Note(Notification::Row(row))).unwrap();
        if chord {
            keys(&mut app, "s");
        } else {
            app.key(KeyEvent::new(
                KeyCode::Char('s'),
                KeyModifiers::ALT | KeyModifiers::SHIFT,
            ));
        }
        assert_eq!(app.agents[0].name, "renamed before key");
        assert_eq!(app.editor.text(), "untouched draft");
        assert!(app.prompt_stashes.is_empty() && app.pending.is_none());
    }
}

#[test]
fn pending_and_unconfirmed_sends_cannot_be_stashed_or_replayed() {
    let mut app = app();
    normal_draft(&mut app, "already submitted");
    let draft = submission(&app);
    let id = draft.id.clone();
    keys(&mut app, " c");
    let receipt = app.register_send(&draft);
    keys(&mut app, "s");
    assert!(app.send_wait.is_some() && !app.has_current_stash());
    assert_eq!(app.editor.text(), "already submitted");
    app.complete_receipt(Receipt::Sent {
        key: receipt,
        id: id.clone(),
        result: Err(OperationError::Unconfirmed("receipt lost".into())),
    });
    keys(&mut app, " cs");
    assert!(app.current_draft_send_pending());
    assert!(!app.has_current_stash() && app.pending.is_none());
    assert_eq!(app.editor.text(), "already submitted");

    // A confirmed send clears its exact draft; it is not recoverable as a stash.
    let mut app = super::test_support::app();
    normal_draft(&mut app, "accepted draft");
    let draft = submission(&app);
    let receipt = app.register_send(&draft);
    app.complete_receipt(Receipt::Sent {
        key: receipt,
        id,
        result: Ok(Disposition::Queued),
    });
    keys(&mut app, " cs");
    assert!(app.editor.text().is_empty() && !app.has_current_stash());
}

#[test]
fn deferred_slash_or_picker_submission_keeps_the_exact_draft() {
    for picker in [false, true] {
        let mut app = app();
        normal_draft(&mut app, "/command stays");
        let draft = submission(&app);
        if picker {
            app.popup.pending_picker = Some(PendingPicker {
                agent: draft.id.clone(),
                revision: draft.revision,
                intent: PickerIntent::Submit(draft),
            });
        } else {
            app.popup.deferred_slash = Some(draft);
        }
        keys(&mut app, " cs");
        assert_eq!(app.editor.text(), "/command stays");
        assert!(app.pending.is_none() && !app.has_current_stash());
        assert!(app.popup.pending_picker.is_some() || app.popup.deferred_slash.is_some());
    }
}

#[test]
fn insert_and_frontmost_help_preserve_key_ownership() {
    let mut app = app();
    app.focus = Focus::Input;
    app.paste("insert");
    keys(&mut app, " cs");
    assert_eq!(app.editor.text(), "insert cs");
    app.key(key(KeyCode::Esc));
    keys(&mut app, " c?");
    assert!(app.help && app.input_owner() == InputOwner::Help);
    keys(&mut app, "s");
    app.key(KeyEvent::new(
        KeyCode::Char('s'),
        KeyModifiers::ALT | KeyModifiers::CONTROL,
    ));
    assert!(app.help && !app.has_current_stash());
    assert_eq!(app.editor.text(), "insert cs");
    assert!(!matches!(app.pending, Some(Work::Send(_))));
}
