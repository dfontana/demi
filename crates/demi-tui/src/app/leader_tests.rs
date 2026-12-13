use super::help::LeaderMenu;
use super::test_support::app;
use super::{App, PickerKind, sync::CommandLane};
use crate::worker::{Completion, Work};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use demi_protocol::control::ModelsResult;
use serde_json::json;

fn press(app: &mut App, code: KeyCode) {
    app.key(KeyEvent::new(code, KeyModifiers::NONE));
}

fn type_keys(app: &mut App, keys: &str) {
    for key in keys.chars() {
        press(app, KeyCode::Char(key));
    }
}

fn models() -> ModelsResult {
    serde_json::from_value(json!({
        "models": [{"provider": "fake", "id": "careful"}],
        "thinkingLevels": ["off", "high"],
        "thinking": "off"
    }))
    .unwrap()
}

#[test]
fn searching_for_a_model_from_the_leader_never_edits_or_consumes_the_draft() {
    let mut app = app();
    app.editor.set_text("unsent message");
    let revision = app.editor_revision;
    type_keys(&mut app, " cm");
    let Some(Work::Models {
        id,
        kind,
        revision: request,
        cycle,
    }) = app.pending.take()
    else {
        panic!("Space c m loads models for the addressed chat");
    };
    assert_eq!(kind, PickerKind::Model);
    assert_eq!(id.0, "agent-a");
    app.command_lane = CommandLane::Owner;
    app.complete(Completion::Models {
        id,
        kind,
        revision: request,
        cycle,
        result: Ok(models()),
    });
    assert!(app.popup.picker.is_some());
    type_keys(&mut app, "car");
    app.paste("eful");
    assert_eq!(app.popup.picker.as_ref().unwrap().query, "careful");
    assert_eq!(app.editor.text(), "unsent message");
    assert_eq!(app.editor_revision, revision);
    press(&mut app, KeyCode::Enter);
    assert!(matches!(app.pending, Some(Work::Configure {
        ref id, model: Some(ref model), revision: None, ..
    }) if id.0 == "agent-a" && model == "fake/careful"));
    assert_eq!(app.editor.text(), "unsent message");
    assert_eq!(app.editor_revision, revision);
}

#[test]
fn first_director_can_be_created_from_an_empty_switcher() {
    let mut app = App::default();
    type_keys(&mut app, " g");
    assert!(
        app.chat_header.is_open(),
        "Space g is available before any chat exists"
    );
    type_keys(&mut app, "n");
    assert!(app.director_create.is_some());
    assert!(
        app.pending.is_none(),
        "choosing a creation form creates nothing yet"
    );
}

#[test]
fn thinking_result_cannot_apply_after_a_recipient_change() {
    let mut app = app();
    type_keys(&mut app, " ct");
    let Some(Work::Models {
        id,
        kind,
        revision,
        cycle,
    }) = app.pending.take()
    else {
        panic!("Space c t loads thinking levels");
    };
    app.selected = Some("agent-b".into());
    app.command_lane = CommandLane::Owner;
    app.complete(Completion::Models {
        id,
        kind,
        revision,
        cycle,
        result: Ok(models()),
    });
    assert!(
        app.pending.is_none(),
        "a stale level lookup cannot configure either recipient"
    );
}

#[test]
fn queued_feed_is_checked_before_a_lifecycle_command_and_inbox_scope_can_drift() {
    use crate::worker::Feed;
    use std::sync::mpsc;

    let mut app = app();
    type_keys(&mut app, " o");
    let (tx, rx) = mpsc::channel();
    app.link.feed = Some(rx);
    tx.send(Feed::Closed("offline".into())).unwrap();
    press(&mut app, KeyCode::Char('k'));
    assert!(app.leader.is_none() && !app.kill_armed() && app.pending.is_none());

    let mut app = super::test_support::app();
    app.open_inbox();
    type_keys(&mut app, " ");
    assert_eq!(app.leader.as_ref().unwrap().menu, LeaderMenu::Root);
    // A push can replace the currently selected request while the menu owns
    // keys; the next key must not act on the replacement or leave the menu's
    // command to the underlying Inbox handler.
    app.inbox.requests.push(serde_json::from_value(json!({
        "id":"new-request","agentId":"agent-a","createdAt":1,"nativeId":"new-request",
        "body":{"kind":"elicitation","request":{"mode":"form","sessionId":"s",
        "message":"toggle?","requestedSchema":{"type":"object","properties":{"answer":{"type":"boolean"}}}}}
    })).unwrap());
    press(&mut app, KeyCode::Char('q'));
    assert!(app.leader.is_none() && app.quit_confirmation.is_none());
}
