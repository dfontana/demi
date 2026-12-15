use super::*;
use crate::app::host::OperationError;
use crate::app::test_support::{FakeHost, connected_app};
use crate::app::{ExternalEditorTarget, Link};
use crate::worker::{Feed, Receipt, Worker};
use crossterm::event::{KeyModifiers, MouseButton, MouseEventKind};
use demi_protocol::daemon::{Disposition, IdParams, Notification};
use ratatui::{Terminal, backend::TestBackend};
use std::sync::mpsc;
use std::time::Duration;

fn chat() -> (App, mpsc::Sender<Feed>) {
    let (mut app, feed) = connected_app();
    app.focus = Focus::Input;
    (app, feed)
}

fn screen(app: &mut App, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| app.draw(frame)).unwrap();
    let buffer = terminal.backend().buffer();
    (0..height)
        .map(|y| {
            (0..width)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn key(app: &mut App, code: KeyCode) {
    app.key(KeyEvent::new(code, KeyModifiers::NONE));
}

fn finish_send(app: &mut App, result: Result<Disposition, OperationError>) {
    let Some(Work::Send(send)) = app.pending.take() else {
        panic!("no Send pending")
    };
    let key = app.register_send(&send);
    app.complete_receipt(Receipt::Sent {
        key,
        id: send.id,
        result,
    });
}

#[test]
fn offline_enter_and_dismissing_issue_do_not_rearm_exact_submission() {
    let (mut app, _feed) = chat();
    let text = "original line\nsecond line";
    app.paste(text);
    key(&mut app, KeyCode::Enter);
    finish_send(
        &mut app,
        Err(OperationError::Unconfirmed(
            "peer closed after request".into(),
        )),
    );
    assert!(app.chat_draft_is_unconfirmed());
    assert!(
        app.current_draft_send_pending(),
        "stash must not admit this draft"
    );
    app.stash_current_prompt();
    assert!(!app.has_current_stash());
    app.external_editor = |_, text| Ok(text.to_owned());
    app.edit_externally(ExternalEditorTarget::Input, None);
    assert!(
        app.chat_draft_is_unconfirmed(),
        "no-op editor return is not new text"
    );

    app.open_issues();
    screen(&mut app, 40, 22);
    key(&mut app, KeyCode::Char('d'));
    assert_eq!(app.issue_origins().count(), 0);
    key(&mut app, KeyCode::Esc);
    assert!(screen(&mut app, 40, 22).contains("Send unconfirmed · Enter inspects"));

    app.lost("feed socket closed".into());
    key(&mut app, KeyCode::Enter);
    let review = screen(&mut app, 40, 22);
    for text in [
        "Send unconfirmed",
        "To agent-a",
        "It may have",
        "arrived. Reconnect",
        "chat and queue",
        "original line",
        "Reconnect first",
    ] {
        assert!(review.contains(text), "{text}: {review}");
    }
    key(&mut app, KeyCode::End);
    assert!(screen(&mut app, 40, 22).contains("peer closed after request"));
    app.paste("r\ns\n");
    app.mouse(MouseEventKind::Down(MouseButton::Left), 3, 20);
    key(&mut app, KeyCode::Char('r'));
    key(&mut app, KeyCode::Enter);
    assert!(app.pending.is_none());
    assert_eq!(app.editor.text(), text);
    key(&mut app, KeyCode::Esc);
    assert!(app.chat_draft_is_unconfirmed());

    app.link.state = Link::Up;
    app.link.connected = true;
    let (_feed, updates) = mpsc::channel();
    app.link.feed = Some(updates);
    key(&mut app, KeyCode::Enter);
    key(&mut app, KeyCode::Char('r'));
    assert!(app.chat_draft_is_unconfirmed(), "no hidden re-arm");
    assert!(screen(&mut app, 54, 28).contains("r re-arm"));
    key(&mut app, KeyCode::Char('r'));
    assert!(!app.chat_draft_is_unconfirmed());
    assert!(app.pending.is_none(), "re-arm is never itself a send");
    key(&mut app, KeyCode::Enter);
    finish_send(&mut app, Ok(Disposition::Sent));
    assert!(app.editor.text().is_empty());
}

#[test]
fn clearing_a_draft_leaves_only_a_catalogued_exact_match_guard() {
    for catalogued in [false, true] {
        let (mut app, _feed) = chat();
        app.paste("previous input");
        key(&mut app, KeyCode::Enter);
        let Some(Work::Send(send)) = &mut app.pending else {
            panic!("no send")
        };
        send.catalogued_prompt = catalogued;
        finish_send(
            &mut app,
            Err(OperationError::Unconfirmed("receipt lost".into())),
        );
        assert!(app.chat_draft_is_unconfirmed());
        key(&mut app, KeyCode::Esc);
        key(&mut app, KeyCode::Char('%'));
        key(&mut app, KeyCode::Char('d'));
        assert!(app.editor.text().is_empty());
        app.request_quit();
        assert_eq!(app.quit, !catalogued);
        if catalogued {
            assert!(screen(&mut app, 40, 22).contains("Local command send checks lost (1)."));
            key(&mut app, KeyCode::Esc);
        }
        // Re-entering exactly the same text is a new ordinary chat draft;
        // a catalogued prompt intentionally fences even this exact repeat.
        app.paste("previous input");
        assert_eq!(app.chat_draft_is_unconfirmed(), catalogued);
    }
}

#[test]
fn ambiguous_stamp_survives_recipient_switch_without_poisoning_another_or_edited_draft() {
    let (mut app, _feed) = chat();
    app.paste("same text");
    key(&mut app, KeyCode::Enter);
    app.selected = Some("agent-b".into());
    app.sync_editor_agent();
    app.paste("same text");
    finish_send(
        &mut app,
        Err(OperationError::Unconfirmed("receipt lost on A".into())),
    );
    key(&mut app, KeyCode::Enter);
    assert!(matches!(app.pending.as_ref(), Some(Work::Send(send)) if send.id.0 == "agent-b"));
    finish_send(&mut app, Ok(Disposition::Sent));
    app.selected = Some("agent-a".into());
    app.sync_editor_agent();
    assert!(app.chat_draft_is_unconfirmed());
    key(&mut app, KeyCode::Enter);
    assert!(app.outbox.review_open());
    key(&mut app, KeyCode::Esc);
    app.paste(" + edited");
    key(&mut app, KeyCode::Enter);
    assert!(
        matches!(app.pending.as_ref(), Some(Work::Send(send)) if send.id.0 == "agent-a" && send.text.contains("+ edited"))
    );
}

#[test]
fn scrolling_outbox_keeps_exact_scope_and_consequence_visible_at_phone_sizes() {
    const ID: &str = "01H23456789ABCDEFGHJKMNPQR";
    let draft = (1..=30)
        .map(|i| format!("payload line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    let evidence = (1..=30)
        .map(|i| format!("transport detail {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    for (width, height) in [(40, 22), (54, 28)] {
        for held in [true, false] {
            let (mut app, _feed) = chat();
            app.agents[0].id = ID.into();
            app.agents[0].name = "Review recipient".into();
            app.selected = Some(ID.into());
            app.sync_editor_agent();
            app.paste(&draft);
            if held {
                app.agents[0].held = 2;
                app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT));
            } else {
                key(&mut app, KeyCode::Enter);
                finish_send(&mut app, Err(OperationError::Unconfirmed(evidence.clone())));
                key(&mut app, KeyCode::Enter);
            }
            let initial = screen(&mut app, width, height);
            assert!(
                app.outbox.review.as_ref().unwrap().painted_accept,
                "{initial}"
            );
            assert!(!initial.contains("payload line 30"), "{initial}");
            key(&mut app, KeyCode::End);
            let end = screen(&mut app, width, height);
            for fixed in [
                "To Review recipient",
                "Recipient ID:",
                ID,
                if held {
                    "Mode: Follow-up"
                } else {
                    "Mode: Send (auto)"
                },
            ] {
                assert_eq!(
                    initial.lines().position(|line| line.contains(fixed)),
                    end.lines().position(|line| line.contains(fixed))
                );
                assert!(end.contains(fixed), "missing {fixed}: {end}");
            }
            if held {
                for fixed in [
                    "Send can release 2 held messages before this draft.",
                    "s send with held",
                    "payload line 30",
                ] {
                    assert!(
                        end.split_whitespace()
                            .collect::<Vec<_>>()
                            .join(" ")
                            .contains(fixed),
                        "missing {fixed}: {end}"
                    );
                }
                key(&mut app, KeyCode::Char('s'));
                assert!(
                    matches!(&app.pending, Some(Work::Send(send)) if send.id.0 == ID && send.mode == SendMode::FollowUp && send.text == draft)
                );
            } else {
                for fixed in [
                    "Re-arm: no send",
                    "retry may",
                    "duplicate.",
                    "r re-arm",
                    "transport detail 30",
                ] {
                    assert!(end.contains(fixed), "missing {fixed}: {end}");
                }
                key(&mut app, KeyCode::Char('r'));
                assert!(!app.chat_draft_is_unconfirmed());
                assert!(app.pending.is_none(), "re-arm is not itself a send");
                assert_eq!(app.editor.text(), draft);
            }
        }
    }
}

#[test]
fn short_lost_send_review_at_end_fits_original_and_transport_evidence() {
    let (mut app, _feed) = chat();
    app.paste("private owner draft");
    key(&mut app, KeyCode::Enter);
    finish_send(
        &mut app,
        Err(OperationError::Unconfirmed(
            "demid closed the connection".into(),
        )),
    );
    key(&mut app, KeyCode::Enter);
    screen(&mut app, 40, 12);
    key(&mut app, KeyCode::End);
    let end = screen(&mut app, 40, 12);
    for text in [
        "Recipient ID: agent-a",
        "Mode: Send (auto)",
        "retry may duplicate.",
        "Original submission",
        "private owner draft",
        "demid closed the connection",
    ] {
        assert!(end.contains(text), "missing {text}: {end}");
    }
    assert!(app.pending.is_none());
}

#[test]
fn outbox_with_unpaintable_exact_id_disarms_previous_review() {
    let (mut app, _feed) = chat();
    let id = "opaque-long-id".repeat(16);
    app.agents[0].id = id.as_str().into();
    app.agents[0].held = 1;
    app.selected = Some(id.as_str().into());
    app.sync_editor_agent();
    app.paste("keep this draft");
    key(&mut app, KeyCode::Enter);
    screen(&mut app, 80, 24);
    assert!(app.outbox.review.as_ref().unwrap().painted_accept);
    let narrow = screen(&mut app, 40, 12);
    assert!(narrow.contains("Resize or Esc to cancel"), "{narrow}");
    assert!(!narrow.contains("s send with held"));
    key(&mut app, KeyCode::Char('s'));
    assert!(app.pending.is_none());
    assert_eq!(app.editor.text(), "keep this draft");
}

#[test]
fn held_send_needs_distinct_visible_review_even_for_running_writer() {
    let (mut app, _feed) = chat();
    app.agents[0].held = 2;
    app.paste("new input");
    app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT));
    key(&mut app, KeyCode::Char('s'));
    assert!(app.pending.is_none(), "accept absent before paint");
    let review = screen(&mut app, 40, 22);
    for text in [
        "Send with held input",
        "To agent-a",
        "Follow-up",
        "2 held messages",
        "before this draft",
        "new input",
        "s send with held",
    ] {
        assert!(
            review
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .contains(text),
            "{text}: {review}"
        );
    }
    key(&mut app, KeyCode::Enter);
    app.key(KeyEvent::new_with_kind(
        KeyCode::Char('s'),
        KeyModifiers::NONE,
        KeyEventKind::Repeat,
    ));
    app.paste("s\n");
    assert!(app.pending.is_none());
    assert_eq!(app.editor.text(), "new input");
    key(&mut app, KeyCode::Esc);
    assert!(app.pending.is_none());
    assert_eq!(app.agents[0].held, 2);

    app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT));
    screen(&mut app, 54, 28);
    app.terminal_resized();
    key(&mut app, KeyCode::Char('s'));
    assert!(
        app.pending.is_none(),
        "a previous mobile frame cannot accept"
    );
    screen(&mut app, 40, 22);
    key(&mut app, KeyCode::Char('s'));
    let Some(Work::Send(send)) = app.pending.as_ref() else {
        panic!("exact confirmation did not queue Send")
    };
    assert_eq!(send.id.0, "agent-a");
    assert_eq!(send.text, "new input");
    assert_eq!(send.mode, SendMode::FollowUp);
    assert_eq!(send.held_review.as_ref().unwrap().count, 2);
    assert_eq!(
        app.editor.text(),
        "new input",
        "still waiting for real receipt"
    );
}

#[test]
fn disconnect_invalidates_held_review_and_arrived_rows_fence_separate_transport() {
    let (mut app, _feed) = chat();
    app.agents[0].held = 1;
    app.paste("new draft");
    key(&mut app, KeyCode::Enter);
    assert!(screen(&mut app, 54, 28).contains("s send with held"));
    app.lost("connection dropped".into());
    assert!(screen(&mut app, 54, 28).contains("State changed"));
    app.link.state = Link::Up;
    app.link.connected = true;
    let (feed, updates) = mpsc::channel();
    app.link.feed = Some(updates);
    let review = screen(&mut app, 54, 28);
    assert!(!review.contains("s send with held"));
    key(&mut app, KeyCode::Char('s'));
    assert!(app.pending.is_none());
    key(&mut app, KeyCode::Esc);

    key(&mut app, KeyCode::Enter);
    screen(&mut app, 54, 28);
    key(&mut app, KeyCode::Char('s'));
    assert!(app.pending.is_some());
    let mut updated = app.agents[0].clone();
    updated.held = 2;
    feed.send(Feed::Note(Notification::Row(updated))).unwrap();
    let (events, receipts) = mpsc::channel();
    let worker = Worker::start(FakeHost {
        events,
        subscribe_gate: None,
        send_gate: Default::default(),
        send_error: None,
    })
    .unwrap();
    app.pump(&worker);
    assert!(app.pending.is_none());
    assert!(app.send_wait.is_none());
    assert_eq!(app.editor.text(), "new draft");
    assert!(app.notice_text().contains("Held state or draft changed"));
    assert!(receipts.recv_timeout(Duration::from_millis(40)).is_err());
}

#[test]
fn held_discovered_after_ordinary_queue_admission_is_not_sent() {
    let (mut app, _feed) = chat();
    app.paste("draft");
    key(&mut app, KeyCode::Enter);
    assert!(app.pending.is_some());
    app.agents[0].held = 1;
    let (events, calls) = mpsc::channel();
    let worker = Worker::start(FakeHost {
        events,
        subscribe_gate: None,
        send_gate: Default::default(),
        send_error: None,
    })
    .unwrap();
    app.pump(&worker);
    assert!(app.pending.is_none());
    assert!(app.send_wait.is_none());
    assert_eq!(app.editor.text(), "draft");
    assert!(app.notice_text().contains("Held input appeared"));
    assert!(calls.recv_timeout(Duration::from_millis(40)).is_err());
}

#[test]
fn send_dispatch_requires_a_live_feed_and_confirmed_recipient_even_with_cached_zero_held() {
    for (change, reason) in [
        (None, "Chat updates unavailable"),
        (
            Some(Feed::Closed("subscription EOF".into())),
            "Chat updates unavailable",
        ),
        (
            Some(Feed::Note(Notification::Lagged)),
            "Chat updates unavailable",
        ),
        (
            Some(Feed::Note(Notification::RowRemoved(IdParams {
                id: "agent-a".into(),
            }))),
            "Recipient no longer confirmed",
        ),
    ] {
        let (mut app, feed) = chat();
        app.paste("draft for A");
        key(&mut app, KeyCode::Enter);
        assert!(app.pending.is_some());
        let revision = app.editor_revision;
        if let Some(change) = change {
            feed.send(change).unwrap();
        } else {
            app.link.feed = None;
        }
        let (events, calls) = mpsc::channel();
        let worker = Worker::start(FakeHost {
            events,
            subscribe_gate: None,
            send_gate: Default::default(),
            send_error: None,
        })
        .unwrap();
        app.pump(&worker);
        assert!(app.pending.is_none() && app.send_wait.is_none());
        assert!(
            app.issue_origins().next().is_none(),
            "not an uncertain Send"
        );
        assert!(app.notice_text().contains(reason));
        if app.selected.as_ref().is_some_and(|id| id.0 == "agent-a") {
            assert_eq!(app.editor.text(), "draft for A");
            assert_eq!(app.editor_revision, revision);
        } else {
            assert!(app.editor.text().is_empty(), "must not retarget to B");
            let draft = &app.drafts[&AgentId::from("agent-a")];
            assert_eq!(draft.editor.text(), "draft for A");
            assert_eq!(draft.revision, revision);
        }
        assert!(calls.recv_timeout(Duration::from_millis(40)).is_err());
    }
}
