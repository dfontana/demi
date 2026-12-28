use super::*;
use crate::app::{
    Focus, LinkState, PendingAction, PendingPicker, PickerIntent, PickerKind, SendMode, Submission,
    Work,
};
use crate::worker::Completion;
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use demi_protocol::agent::AgentRow;
use demi_protocol::interaction::{InteractionRequest, RequestBody};
use demi_protocol::meta::DemiMeta;
use ratatui::{Terminal, backend::TestBackend};
use serde_json::json;
use std::time::{Duration, Instant};

fn worker(id: &str) -> AgentRow {
    serde_json::from_value(json!({
        "id": id, "name": id, "role": "worker", "depth": 0, "harness": "pi",
        "cwd": "/tmp", "lifecycle": {"state": "running"}, "status": "idle", "openRequests": 0,
    }))
    .unwrap()
}

fn request(id: &str, agent: &str) -> InteractionRequest {
    serde_json::from_value(json!({
        "id": id, "nativeId": id, "agentId": agent, "createdAt": 1,
        "body": {"kind": "elicitation", "request": {
            "mode": "form", "sessionId": "s", "message": format!("Question {id}"),
            "requestedSchema": {"type": "object", "properties": {
                "answer": {"type": "string", "default": "Answer draft"}
            }}
        }}
    }))
    .unwrap()
}

fn app() -> App {
    App {
        agents: vec![worker("a"), worker("b")],
        selected: Some("a".into()),
        editor_agent: Some("a".into()),
        link: LinkState {
            state: Link::Up,
            connected: true,
            ..LinkState::default()
        },
        ..App::default()
    }
}

fn render(app: &mut App, width: u16, height: u16) -> Vec<String> {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| app.draw(frame)).unwrap();
    let buffer = terminal.backend().buffer();
    (0..height)
        .map(|y| (0..width).map(|x| buffer[(x, y)].symbol()).collect())
        .collect()
}

#[test]
fn send_belongs_to_actual_draft_then_falls_back_to_current_pane() {
    let mut app = app();
    app.focus = Focus::Input;
    app.editor.set_text("keep editing");
    assert!(app.queue(Work::Send(Submission::new(
        "a".into(),
        "sent revision".into(),
        SendMode::Auto,
        1,
    ))));
    for (width, height) in [(80, 24), (40, 12), (28, 8), (18, 5)] {
        let rows = render(&mut app, width, height);
        let input = app.hit_rects.input_rect;
        assert!(rows[usize::from(input.y)].contains("Sending to a…"));
        assert!(rows[usize::from(input.y + 1)].contains("keep editing"));
        assert!(!rows.last().unwrap().contains("Sending"));
    }

    app.selected = Some("b".into());
    let rows = render(&mut app, 28, 8);
    let input = app.hit_rects.input_rect;
    assert!(
        rows[..usize::from(input.y)]
            .iter()
            .any(|row| row.contains("Sending to a…"))
    );
    assert!(!rows[usize::from(input.y)].contains("Sending"));
    assert!(rows.iter().any(|row| row.contains("To b")));
}

#[test]
fn answer_and_attach_keep_distinct_targets_and_owners() {
    let mut app = app();
    app.action = Some(PendingAction {
        agent: "a".into(),
        attach: true,
        request: None,
        events: None,
        ready: false,
    });
    app.inbox.requests = vec![request("one", "b"), request("two", "a")];
    app.open_inbox();
    app.inbox.detail_open = true;
    app.answer_inbox(false);
    let rows = render(&mut app, 40, 12);
    assert!(app.hit_rects.input_rect.is_empty());
    let attach = rows
        .iter()
        .position(|row| row.contains("Attach to a: waiting for turn"))
        .unwrap();
    let answer = rows
        .iter()
        .position(|row| row.contains("Answering b’s request…"))
        .unwrap();
    assert!(attach < answer);
    assert!(
        rows[answer + 1..]
            .iter()
            .any(|row| row.contains("Answer draft"))
    );

    let short = render(&mut app, 18, 5);
    assert!(short.iter().any(|row| row.contains("Answer draft")));

    app.change_request(1);
    let rows = render(&mut app, 40, 12);
    let original = rows
        .iter()
        .position(|row| row.contains("Answering b’s request…"))
        .unwrap();
    let current = rows.iter().position(|row| row.contains("From a")).unwrap();
    assert!(
        original < current,
        "old request falls back above current request content"
    );
}

#[test]
fn attach_interrupt_cue_uses_the_same_target_as_the_key_and_hides_under_modal_owners() {
    let mut app = app();
    app.action = Some(PendingAction {
        agent: "a".into(),
        attach: true,
        request: None,
        events: None,
        ready: false,
    });
    app.inbox.requests = vec![request("one", "b")];
    app.open_inbox();
    app.inbox.detail_open = true;
    let rows = render(&mut app, 40, 12);
    assert!(
        rows.iter()
            .any(|row| row.contains("Attach to a: waiting for turn"))
    );
    assert!(rows.iter().any(|row| row.contains("Ctrl+C: interrupt b")));
    assert!(!rows.iter().any(|row| row.contains("Ctrl+C: interrupt a")));
    let has_cue = |app: &App| {
        PaneFeedback::collect(app, true, false)
            .pane
            .iter()
            .any(|line| line.to_string().contains("Ctrl+C:"))
    };
    app.help = true;
    assert!(!has_cue(&app));
    let interrupt = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
    app.key(interrupt);
    assert!(app.pending.is_none());
    app.help = false;
    app.focus = Focus::Board;
    assert!(!has_cue(&app));
    app.focus = Focus::Inbox;
    app.key(interrupt);
    assert!(matches!(&app.pending, Some(Work::Interrupt { id, .. }) if id.0 == "b"));
    assert!(
        !has_cue(&app),
        "a second interrupt is blocked by the pending write"
    );
}

#[test]
fn late_catalog_caches_native_panel_without_covering_a_board_or_reader() {
    use demi_protocol::control::{AgentCommand, CommandAction, CommandSource};
    let catalog = AgentCommand {
        name: "panel".into(),
        description: None,
        source: CommandSource::Extension,
        action: CommandAction::NativePanel,
    };
    let press = |app: &mut App, code| app.key(KeyEvent::new(code, KeyModifiers::NONE));
    for (leader_path, reader) in [("br", false), ("l", true)] {
        let mut app = app();
        app.focus = Focus::Input;
        app.editor.set_text("/panel");
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::Enter);
        assert!(app.popup.deferred_slash.is_some());
        press(&mut app, KeyCode::Char(' '));
        for ch in leader_path.chars() {
            press(&mut app, KeyCode::Char(ch));
        }
        assert_eq!(app.message.is_open(), reader);
        if !reader {
            assert_eq!(app.focus, Focus::Board);
        }
        app.complete(Completion::Commands {
            id: "a".into(),
            result: Ok(vec![catalog.clone()]),
        });
        assert!(app.popup.deferred_slash.is_none());
        assert_eq!(app.message.is_open(), reader);
        assert!(!app.panels.active() && app.panel_work().is_none());
        assert_eq!(app.editor.text(), "/panel");
        press(&mut app, KeyCode::Esc);
        app.focus = Focus::Input;
        render(&mut app, 80, 20);
        assert!(
            app.panel_work().is_none(),
            "returning to the draft is not consent to open"
        );
        press(&mut app, KeyCode::Enter);
        assert!(matches!(app.panel_work(), Some(Work::OpenPanel { .. })));
    }
}

#[test]
fn slash_catalog_failure_is_local_to_the_origin_and_no_longer_looks_pending() {
    let mut app = app();
    app.focus = Focus::Input;
    app.editor.set_text("/mo");
    app.complete(Completion::Commands {
        id: "a".into(),
        result: Err("Catalog refused".into()),
    });
    let rows = render(&mut app, 40, 12);
    assert!(
        rows.iter()
            .any(|row| row.contains("Error: Catalog refused"))
    );
    assert!(rows.iter().any(|row| row.contains("Enter retries")));
    assert!(
        !rows
            .iter()
            .any(|row| row.contains("Loading slash commands"))
    );
    assert!(!app.notice_visible());
    let compact = render(&mut app, 18, 5);
    assert!(compact.iter().any(|row| row.contains("Error: retry ↵")));

    app.selected = Some("b".into());
    let rows = render(&mut app, 40, 12);
    assert!(!rows.iter().any(|row| row.contains("Catalog refused")));
}

#[test]
fn pending_scoped_picker_is_not_duplicated_on_the_pane() {
    let mut app = app();
    app.focus = Focus::Input;
    app.editor.set_text("/model");
    assert!(app.queue(Work::Models {
        id: "a".into(),
        kind: PickerKind::Model,
        revision: Some(app.editor_revision),
        cycle: false,
    }));
    app.popup.pending_picker = Some(PendingPicker {
        agent: "a".into(),
        revision: app.editor_revision,
        intent: PickerIntent::Slash(PickerKind::Model),
    });
    let rows = render(&mut app, 40, 12);
    let popup = app.hit_rects.slash_popup.expect("picker owns wait label").0;
    let label = "Loading scoped models for a…";
    assert!(rows[usize::from(popup.y + 1)].contains(label));
    assert_eq!(rows.iter().filter(|row| row.contains(label)).count(), 1);

    app.popup.pending_picker = None;
    app.selected = Some("b".into());
    let rows = render(&mut app, 40, 12);
    let label_row = rows.iter().position(|row| row.contains(label)).unwrap();
    assert!(label_row < usize::from(app.hit_rects.transcript_inner.y));
}

#[test]
fn check_summaries_survive_notice_expiry_and_board_navigation() {
    let mut app = app();
    let send = RecoveryOrigin::Send("a".into());
    let attach = RecoveryOrigin::Attach("b".into());
    app.recovery(
        send,
        Severity::Error,
        "Send receipt lost",
        "Inspect the queue.",
    );
    app.recovery(
        attach,
        Severity::Warning,
        "Attach receipt lost",
        "Check the writer.",
    );
    app.notice(Severity::Info, "Other result");
    let chat = render(&mut app, 40, 12);
    assert!(chat.iter().any(|row| row.contains("Other result")));
    assert!(chat[usize::from(app.hit_rects.input_rect.y)].contains("Check: send to a"));
    assert!(chat.iter().any(|row| row.contains("Check: attach to b")));

    assert!(app.expire_message(Instant::now() + Duration::from_secs(11)));
    app.board.open_repos();
    app.focus = Focus::Board;
    app.link.problem = Some("Disconnected".into());
    app.link.connected = false;
    let board = render(&mut app, 40, 12);
    for label in [
        "Check: send to a",
        "Check: attach to b",
        "Offline · reconnecting",
    ] {
        assert!(
            board.iter().any(|row| row.contains(label)),
            "{label}: {board:?}"
        );
        assert!(!board.last().unwrap().contains(label));
    }
    assert!(!board.iter().any(|row| row.contains("Other result")));
}

#[test]
fn held_answer_key_cannot_submit_or_cancel_the_acknowledged_custom_successor() {
    fn meta(mut request: InteractionRequest, meta: DemiMeta) -> InteractionRequest {
        let RequestBody::Elicitation(form) = &mut request.body else {
            panic!("expected elicitation");
        };
        meta.write(&mut form.meta);
        request
    }
    let mut wire = serde_json::to_value(request("choose", "a")).unwrap();
    wire["body"]["request"]["requestedSchema"]["properties"]["answer"] =
        json!({"type": "string", "enum": ["Listed", "Custom"]});
    let choices = meta(
        serde_json::from_value(wire).unwrap(),
        DemiMeta {
            custom_answer_option: Some("Custom".into()),
            ..DemiMeta::default()
        },
    );
    let successor = meta(
        request("custom", "a"),
        DemiMeta {
            continues_request: Some(choices.id.clone()),
            ..DemiMeta::default()
        },
    );
    let mut app = app();
    app.inbox.requests = vec![choices.clone()];
    app.open_inbox();
    let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
    app.key(enter);
    app.key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    app.key(enter);
    let Some(Work::Respond { id, revision, .. }) = app.pending.take() else {
        panic!("expected chosen custom option");
    };
    assert_eq!(id, choices.id);
    app.inbox.requests = vec![successor.clone()];
    app.clamp_inbox();
    app.complete(Completion::Responded {
        agent: choices.agent_id.clone(),
        id,
        revision,
        result: Ok(()),
    });
    assert!(app.inbox_editor_active());
    let draft = app.inbox.editor.text();

    for (code, modifiers) in [
        (KeyCode::Enter, KeyModifiers::NONE),
        (KeyCode::Enter, KeyModifiers::ALT),
        (KeyCode::Esc, KeyModifiers::NONE),
        (KeyCode::Char('x'), KeyModifiers::CONTROL),
    ] {
        app.key(KeyEvent::new_with_kind(
            code,
            modifiers,
            KeyEventKind::Repeat,
        ));
        assert!(app.pending.is_none());
        assert_eq!(app.inbox.editor.text(), draft);
    }
    app.key(KeyEvent::new_with_kind(
        KeyCode::Char('!'),
        KeyModifiers::NONE,
        KeyEventKind::Repeat,
    ));
    assert_ne!(app.inbox.editor.text(), draft, "typing repeat stays intact");
    app.key(enter);
    assert!(
        app.pending.is_none(),
        "a repeat does not re-arm review Enter"
    );
    app.key(KeyEvent::new_with_kind(
        KeyCode::Enter,
        KeyModifiers::NONE,
        KeyEventKind::Release,
    ));
    app.key(enter);
    assert!(matches!(app.pending, Some(Work::Respond { id, .. }) if id == successor.id));
}

#[test]
fn request_error_is_local_and_does_not_follow_another_request() {
    let mut app = app();
    app.inbox.requests = vec![request("one", "a"), request("two", "a")];
    app.open_inbox();
    app.inbox.detail_open = true;
    app.inbox_issue(&"one".into(), "Cannot encode response");
    let rows = render(&mut app, 40, 12);
    assert!(
        rows.iter()
            .any(|row| row.contains("Error: Cannot encode response"))
    );
    assert!(!app.notice_visible());

    app.change_request(1);
    let rows = render(&mut app, 40, 12);
    assert!(!rows.iter().any(|row| row.contains("Cannot encode")));
}

#[test]
fn older_history_wait_and_expired_gap_use_transcript_chrome_not_hit_rows() {
    let mut app = app();
    app.transcript.older_due = true;
    let rows = render(&mut app, 40, 12);
    let first_hit = usize::from(app.hit_rects.transcript_inner.y);
    assert!(rows[first_hit - 1].contains("Loading older history…"));

    app.transcript.older_due = false;
    app.transcript.history_gap = true;
    let rows = render(&mut app, 40, 12);
    assert!(rows[first_hit - 1].contains("History gap · launch logs expired"));
    assert!(!rows.iter().any(|row| row.contains("Start of history")));
}

#[test]
fn clipped_banner_does_not_hide_the_next_fitting_banner() {
    let mut app = app();
    app.notice(Severity::Info, "very long notice ".repeat(5));
    let rows = render(&mut app, 40, 6);
    assert!(rows.iter().any(|row| row.contains("very long")), "{rows:?}");
    app.notice(Severity::Info, "Fits");
    let rows = render(&mut app, 40, 6);
    assert!(rows.iter().any(|row| row.contains("Fits")), "{rows:?}");

    app.recovery(
        RecoveryOrigin::Attach("a".into()),
        Severity::Error,
        "Attach not confirmed",
        "check the lease",
    );
    app.expire_message(Instant::now() + Duration::from_secs(11));
    let rows = render(&mut app, 40, 6);
    assert!(
        rows.iter().any(|row| row.contains("Check: attach")),
        "{rows:?}"
    );
}

#[test]
fn passive_notice_does_not_displace_the_only_editable_line() {
    let mut app = app();
    app.focus = Focus::Input;
    app.editor.set_text("draft");
    app.notice(Severity::Error, "A failure");
    let rows = render(&mut app, 18, 5);
    assert!(rows.iter().any(|row| row.contains("draft")));
    assert!(!rows.iter().any(|row| row.contains("A failure")));
    assert!(app.notice_visible());
    for (width, height) in [(0, 0), (0, 8), (12, 0), (1, 1), (2, 3)] {
        render(&mut app, width, height);
        app.focus = Focus::Inbox;
        render(&mut app, width, height);
        app.focus = Focus::Board;
        render(&mut app, width, height);
        app.focus = Focus::Input;
    }
}
