use super::*;
use crate::app::test_support::{FakeHost, connected_app, page};
use crate::app::{AgentDraft, Hydration, Link, Snapshot};
use crate::worker::{Completion, Feed, Receipt, Worker};
use crossterm::event::{KeyModifiers, MouseButton, MouseEventKind};
use demi_protocol::agent::AgentRow;
use demi_protocol::conversation::Conversation;
use demi_protocol::daemon::{Disposition, Notification};
use demi_protocol::event::EventEnvelope;
use demi_protocol::ids::Cursor;
use ratatui::{Terminal, backend::TestBackend};
use serde_json::json;
use std::sync::mpsc;

const NAME: &str = "Cedar / North desk";
const INITIAL: Conversation = Conversation {
    generation: 0,
    first_launch: 1,
    launch: 2,
    turn: 7,
};
const NEXT: Conversation = Conversation {
    generation: 1,
    first_launch: 3,
    launch: 3,
    turn: 7,
};

fn app() -> (App, mpsc::Sender<Feed>) {
    let (mut app, feed) = connected_app();
    app.fresh.available = true;
    app.agents[0].role = Role::Director;
    app.agents[0].name = NAME.into();
    app.agents[0].conversation = Some(INITIAL);
    app.primary_director_id = app.selected.clone();
    app.focus = Focus::Input;
    (app, feed)
}

fn key(app: &mut App, code: KeyCode, kind: KeyEventKind) {
    app.key(KeyEvent::new_with_kind(code, KeyModifiers::NONE, kind));
}

fn press(app: &mut App, code: KeyCode) {
    key(app, code, KeyEventKind::Press);
}

fn screen(app: &mut App, (width, height): (u16, u16)) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|f| app.draw(f)).unwrap();
    let buf = terminal.backend().buffer();
    (0..height)
        .map(|y| {
            (0..width)
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn rotate(app: &mut App) -> AgentRow {
    let mut row = app.agents[0].clone();
    row.conversation = Some(NEXT);
    app.notify(Notification::Row(row.clone()));
    row
}

fn enter_review(app: &mut App) {
    app.editor.set_text("/new");
    press(app, KeyCode::Enter);
    assert!(app.fresh.review_open(), "{}", app.notice_text());
    assert!(app.pending.is_none());
}

#[test]
fn review_is_discoverable_and_requires_a_new_enter_at_three_sizes() {
    for size in [(120, 24), (54, 28), (40, 22)] {
        let (mut app, _feed) = app();
        let shown = screen(&mut app, size);
        let footer = shown.lines().last().unwrap();
        assert!(
            footer.contains("Enter send")
                && footer.contains("Esc normal")
                && !footer.contains("/new"),
            "{size:?}\n{shown}"
        );
        app.editor.set_text("/ne");
        assert!(
            app.slash_matches()
                .unwrap()
                .iter()
                .any(|command| command.name == "new")
        );
        enter_review(&mut app);
        key(&mut app, KeyCode::Enter, KeyEventKind::Release);
        press(&mut app, KeyCode::Enter); // Before any confirmation was painted.
        assert!(app.pending.is_none());
        let modal = screen(&mut app, size);
        let words = modal.split_whitespace().collect::<Vec<_>>().join(" ");
        for text in [
            "Fresh conversation",
            &format!("Start a fresh conversation with {NAME}?"),
            "Your director, projects and workers stay. Previous conversation history is archived.",
            "Shared discussion context starts fresh too. Future deliveries can still arrive.",
            "Enter start fresh · Esc cancel",
        ] {
            assert!(words.contains(text), "{text} {size:?}\n{modal}");
        }
        key(&mut app, KeyCode::Enter, KeyEventKind::Repeat);
        press(&mut app, KeyCode::Enter); // Raw repeat bytes also look like presses.
        app.mouse(MouseEventKind::Down(MouseButton::Left), 3, size.1 - 1);
        app.mouse(MouseEventKind::Up(MouseButton::Left), 3, size.1 - 1);
        app.paste("ignored paste");
        assert!(app.pending.is_none());
        assert_eq!(app.editor.text(), "/new");
        press(&mut app, KeyCode::Esc);
        assert!(!app.fresh.review_open());
        assert_eq!(app.editor.text(), "/new");
        enter_review(&mut app);
        screen(&mut app, size);
        key(&mut app, KeyCode::Enter, KeyEventKind::Release);
        press(&mut app, KeyCode::Enter);
        let Some(Work::DirectorFresh { params, .. }) = app.pending.take() else {
            panic!("no confirmed operation")
        };
        assert_eq!(params.id, AgentId::from("agent-a"));
        assert_eq!(params.name, NAME);
        assert_eq!(params.expected, INITIAL);
        assert_eq!(params.operation_id.len(), 26);
        assert!(
            params
                .operation_id
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
        );
    }
}

#[test]
fn held_input_or_a_changed_row_stays_blocked_even_if_status_recovers() {
    let (mut app, feed) = app();
    app.agents[0].held = 2;
    app.editor.set_text("/new");
    press(&mut app, KeyCode::Enter);
    assert!(app.notice_text().contains("Held or queued input remains"));
    assert!(!app.fresh.review_open());
    app.agents[0].held = 0;
    enter_review(&mut app);
    screen(&mut app, (40, 22));
    let row = app.agents[0].clone();
    let mut held = row.clone();
    held.held = 1;
    feed.send(Feed::Note(Notification::Row(held))).unwrap();
    feed.send(Feed::Note(Notification::Row(row))).unwrap();
    key(&mut app, KeyCode::Enter, KeyEventKind::Release);
    press(&mut app, KeyCode::Enter);
    let stale = screen(&mut app, (40, 22));
    assert!(stale.contains("Director context changed"), "{stale}");
    assert!(!stale.contains("Enter start fresh"));
    assert!(app.pending.is_none());
    press(&mut app, KeyCode::Esc);
    enter_review(&mut app);
    rotate(&mut app);
    assert!(app.fresh.review.as_ref().unwrap().stale);
    assert_eq!(app.editor.text(), "/new");
}

#[test]
fn new_is_reserved_without_falling_through_to_pi_or_a_native_panel() {
    let (mut app, _feed) = app();
    let mut native = (*COMMAND).clone();
    native.action = CommandAction::NativePanel;
    app.commands.insert("agent-a".into(), vec![native.clone()]);
    app.commands.insert("agent-b".into(), vec![native]);
    enter_review(&mut app);
    press(&mut app, KeyCode::Esc);
    // An unsupported connection must not run the harness's command either.
    app.fresh.available = false;
    press(&mut app, KeyCode::Enter);
    assert!(!app.fresh.review_open() && !app.panels.active() && app.pending.is_none());
    app.fresh.available = true;
    app.selected = Some("agent-b".into());
    app.sync_editor_agent();
    app.editor.set_text("/new");
    press(&mut app, KeyCode::Enter);
    assert!(!app.fresh.review_open() && !app.panels.active() && app.pending.is_none());
    assert!(
        app.notice_text()
            .contains("only available in owner General")
    );
}

fn line(text: &str, launch: u32) -> EventEnvelope {
    serde_json::from_value(json!({
        "agentId": "agent-a", "cursor": {"launch": launch,"seq": 8,"idx": 0},"at":1,
        "event":{"type":"update", "data":{"sessionUpdate":"user_message_chunk", "content":{"type":"text","text":text}}}
    })).unwrap()
}

#[test]
fn same_id_rotation_forgets_old_view_and_paging_but_keeps_drafts() {
    let (mut app, _feed) = app();
    let old = line("archived marker", 2);
    app.hydrated(None, page(vec![old.clone()], Some(old.cursor), None));
    app.transcript.sync_entries();
    app.commands.insert("agent-a".into(), vec![]);
    app.history
        .insert("agent-a".into(), vec!["previous prompt".into()]);
    app.editor.set_text("not yet submitted");
    app.drafts.insert("agent-b".into(), AgentDraft::default());
    app.drafts
        .get_mut(&AgentId::from("agent-b"))
        .unwrap()
        .editor
        .set_text("other agent draft");
    assert!(screen(&mut app, (54, 28)).contains("archived marker"));
    rotate(&mut app);
    assert_eq!(app.editor.text(), "not yet submitted");
    assert_eq!(
        app.drafts[&AgentId::from("agent-b")].editor.text(),
        "other agent draft"
    );
    assert!(app.commands.is_empty() && app.history.is_empty());
    app.transcript.hydrate_due = false; // newest-page request has started
    app.hydrated(None, page(vec![old.clone()], Some(old.cursor), None));
    app.event(old);
    assert!(matches!(&app.transcript.hydration, Hydration::Loading(buffer) if buffer.is_empty()));
    assert!(!screen(&mut app, (54, 28)).contains("archived marker"));
    app.transcript.hydrate_due = false;
    let mut current = page(Vec::new(), None, None);
    current.conversation_generation = 1;
    app.hydrated(None, current);
    assert!(screen(&mut app, (54, 28)).contains("Fresh conversation · no messages yet"));
    app.event(line("first new message", 3));
    app.transcript.sync_entries();
    assert!(screen(&mut app, (54, 28)).contains("first new message"));
    assert_eq!(
        app.since()[&AgentId::from("agent-a")],
        Cursor {
            launch: 3,
            seq: 8,
            idx: 0
        }
    );
}

#[test]
fn epoch_change_stops_pending_send_and_old_receipt_cannot_clear_draft_after_reconnect() {
    let (mut app, feed) = app();
    let (events, calls) = mpsc::channel();
    let worker = Worker::start(FakeHost {
        events,
        subscribe_gate: None,
        send_gate: Default::default(),
        send_error: None,
    })
    .unwrap();
    app.editor.set_text("still mine");
    press(&mut app, KeyCode::Enter);
    assert!(matches!(app.pending, Some(Work::Send(_))));
    let mut row = app.agents[0].clone();
    row.conversation = Some(NEXT);
    feed.send(Feed::Note(Notification::Row(row))).unwrap();
    app.pump(&worker);
    assert!(app.pending.is_none());
    assert!(app.notice_text().contains("action not attempted"));
    assert!(calls.try_recv().is_err());
    assert_eq!(app.editor.text(), "still mine");

    let (mut app, _feed) = self::app();
    app.editor.set_text("possibly sent");
    press(&mut app, KeyCode::Enter);
    let Some(Work::Send(send)) = app.pending.take() else {
        panic!("missing queued Send")
    };
    let key = app.register_send(&send);
    app.lost("lost socket".into());
    app.complete_receipt(Receipt::Sent {
        key,
        id: send.id,
        result: Ok(Disposition::Queued),
    });
    assert_eq!(app.editor.text(), "possibly sent");
    assert!(app.deferred_send_receipt.is_some());
    app.link.state = Link::Up;
    app.link.connected = true;
    let row = rotate(&mut app);
    let stale = AgentRow {
        conversation: Some(INITIAL),
        ..row
    };
    app.apply_snapshot(Ok(Snapshot {
        agents: vec![stale, app.agents[1].clone()],
        director_fresh_available: true,
        primary_director_id: app.primary_director_id.clone(),
        ..Snapshot::default()
    }));
    app.pump(&worker);
    assert_eq!(app.editor.text(), "possibly sent");
    assert!(app.send_wait.is_none() && app.deferred_send_receipt.is_none());
    assert!(app.notice_text().contains("Accepted before reset"));
}

#[test]
fn noncommit_outcomes_are_visible_even_with_long_names() {
    for (error, label) in [
        (
            OperationError::NotAttempted("lost network".into()),
            "Fresh not attempted",
        ),
        (OperationError::Refused("busy".into()), "Fresh refused"),
    ] {
        let (mut app, _feed) = app();
        enter_review(&mut app);
        let review = app.fresh.review.take().unwrap();
        app.fresh_done(review.params, review.revision, Err(error));
        let rendered = screen(&mut app, (40, 22));
        assert!(rendered.contains(label), "{rendered}");
        assert_eq!(app.editor.text(), "/new");
    }
}

#[test]
fn receipt_distinguishes_committed_startup_issue_from_uncertainty_and_preserves_new_draft() {
    let (mut app, _feed) = app();
    enter_review(&mut app);
    screen(&mut app, (54, 28));
    key(&mut app, KeyCode::Enter, KeyEventKind::Release);
    press(&mut app, KeyCode::Enter);
    let Some(Work::DirectorFresh { params, revision }) = app.pending.take() else {
        panic!("no command")
    };
    app.complete(Completion::DirectorFresh {
        params: params.clone(),
        revision,
        result: Err(OperationError::Unconfirmed("lost reply".into())),
    });
    assert!(screen(&mut app, (40, 22)).contains("Fresh not confirmed"));
    assert_eq!(app.conversation_generation(&params.id), 0);
    assert!(app.pending.is_none());
    app.editor.set_text("later draft");
    app.editor_revision += 1;
    app.complete(Completion::DirectorFresh {
        params: params.clone(),
        revision,
        result: Ok(FreshResult {
            generation: 1,
            startup_notice: Some("could not start writer".into()),
        }),
    });
    assert_eq!(app.editor.text(), "later draft");
    assert_eq!(app.conversation_generation(&params.id), 1);
    assert!(!app.conversation_row_current(&params.id));
    let notice = app.notice_text();
    assert!(notice.contains("committed") && notice.contains("Pi not ready"));
    let rendered = screen(&mut app, (40, 22));
    assert!(
        rendered.contains("Fresh committed: Pi not ready"),
        "{rendered}"
    );
    assert_eq!(app.issue_origins().count(), 2);
    rotate(&mut app);
    assert!(app.conversation_row_current(&params.id));
}
