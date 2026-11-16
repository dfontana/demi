use super::*;

#[path = "../transcript_selection_tests.rs"]
mod transcript_selection;
use crossterm::event::KeyEventKind;
use ratatui::backend::TestBackend;
use ratatui::style::{Color, Modifier};
use ratatui::widgets::Widget;
use std::sync::mpsc::{self, Receiver, Sender};

fn key(c: char) -> KeyEvent {
    KeyEvent::new(CrosstermKeyCode::Char(c), KeyModifiers::NONE)
}
fn code(c: CrosstermKeyCode) -> KeyEvent {
    KeyEvent::new(c, KeyModifiers::NONE)
}
fn ctrl(c: char) -> KeyEvent {
    KeyEvent::new(CrosstermKeyCode::Char(c), KeyModifiers::CONTROL)
}
fn row(id: &str) -> AgentRow {
    serde_json::from_value(json!({"id":id,"name":id,"role":"worker","depth":0,
        "harness":"pi","cwd":"/tmp","lifecycle":{"state":"running"},"status":"idle",
        "openRequests":0,"subagentsRunning":0}))
    .unwrap()
}
fn tree_agent(id: &str, name: &str, parent: Option<&str>) -> AgentRow {
    let mut agent = row(id);
    agent.name = name.into();
    agent.parent_id = parent.map(AgentId::from);
    agent
}
fn request(id: &str, agent: &str, property: Value) -> InteractionRequest {
    serde_json::from_value(json!({"id":id,"agentId":agent,"createdAt":1,"nativeId":id,
        "body":{"kind":"elicitation","request":{"mode":"form","sessionId":"s",
        "message":format!("question-{id}"),"requestedSchema":{"type":"object","properties":{"answer":property}}}}})).unwrap()
}
fn text_request(id: &str, agent: &str) -> InteractionRequest {
    request(
        id,
        agent,
        json!({"type":"string","default":format!("default-{id}")}),
    )
}
fn updated_request(
    request: &InteractionRequest,
    message: &str,
    answer_schema: Value,
) -> InteractionRequest {
    let mut wire = serde_json::to_value(request).unwrap();
    wire["body"]["request"]["message"] = json!(message);
    wire["body"]["request"]["requestedSchema"]["properties"]["answer"] = answer_schema;
    serde_json::from_value(wire).unwrap()
}
fn app() -> App {
    App {
        agents: vec![row("agent-a"), row("agent-b")],
        selected: Some("agent-a".into()),
        editor_agent: Some("agent-a".into()),
        link_state: LinkState {
            connected: true,
            ..LinkState::default()
        },
        ..App::default()
    }
}
fn screen(app: &mut App, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|f| app.draw(f)).unwrap();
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

struct ExternalEditorResult {
    original: String,
    result: Result<String, String>,
}

thread_local! {
    // A one-shot, thread-local replacement avoids real terminal/process work
    // and process-global $EDITOR changes, but exercises handoff bookkeeping.
    static EXTERNAL_EDITOR_RESULT: RefCell<Option<ExternalEditorResult>> = const { RefCell::new(None) };
}

pub(super) fn external_editor_result(app: &App, text: &str) -> Option<Result<String, String>> {
    EXTERNAL_EDITOR_RESULT.with(|slot| {
        slot.borrow_mut().take().map(|stub| {
            assert!(
                app.redraw_after_external,
                "redraw must be armed before invocation"
            );
            assert_eq!(text, stub.original, "the caller must send its own draft");
            assert!(!app.visible, "the editor runs while Demi is hidden");
            assert_eq!(app.title_request_count, None, "invalidate before editing");
            stub.result
        })
    })
}

fn check_external_editor_key(focus: Focus, result: Result<String, String>) {
    let mut app = app();
    app.inbox.requests = vec![text_request("A", "agent-a")];
    app.open_inbox();
    app.focus = focus;
    app.editor.set_text("input draft");
    app.inbox.inbox_editor.set_text("inbox draft");
    app.editor_revision = 7;
    app.inbox.inbox_revision = 19;
    app.set_status_kind(StatusKind::Disconnected, "existing status".into());
    app.title_request_count = Some(1);
    app.link_state.reported_presence = Some(app.presence());
    let input = focus == Focus::Input;
    let original = if input { "input draft" } else { "inbox draft" };
    EXTERNAL_EDITOR_RESULT.with(|slot| {
        assert!(slot.borrow().is_none());
        *slot.borrow_mut() = Some(ExternalEditorResult {
            original: original.into(),
            result: result.clone(),
        });
    });

    assert!(app.key(ctrl('g')).is_none());

    EXTERNAL_EDITOR_RESULT.with(|slot| assert!(slot.borrow().is_none(), "editor was invoked"));
    assert!(app.redraw_after_external);
    assert!(app.visible);
    assert_eq!(app.title_request_count, None);
    assert_eq!(app.link_state.reported_presence, None);
    let (expected_text, increment, status, kind) = match &result {
        Ok(text) => (
            text.as_str(),
            1,
            "existing status",
            StatusKind::Disconnected,
        ),
        Err(error) => (original, 0, error.as_str(), StatusKind::Message),
    };
    assert_eq!(
        app.editor.text(),
        if input { expected_text } else { "input draft" }
    );
    assert_eq!(
        app.inbox.inbox_editor.text(),
        if input { "inbox draft" } else { expected_text }
    );
    assert_eq!(app.editor_revision, 7 + if input { increment } else { 0 });
    assert_eq!(
        app.inbox.inbox_revision,
        19 + if input { 0 } else { increment }
    );
    assert_eq!(app.status, status);
    assert_eq!(app.status_kind, kind);
    assert_eq!(app.focus, focus);
    assert!(app.pending.is_none());
}

#[test]
fn input_external_editor_success_unchanged_and_error_preserve_target_and_status() {
    for result in [
        Ok("edited input".into()),
        Ok("input draft".into()),
        Err("editor failed".into()),
    ] {
        check_external_editor_key(Focus::Input, result);
    }
}

#[test]
fn inbox_external_editor_success_unchanged_and_error_preserve_target_and_status() {
    for result in [
        Ok("edited answer".into()),
        Ok("inbox draft".into()),
        Err("editor failed".into()),
    ] {
        check_external_editor_key(Focus::Inbox, result);
    }
}

#[test]
fn terminal_handoff_reports_hidden_presence_and_retransmits_images_on_return() {
    let (commands, received) = mpsc::sync_channel(4);
    let (_replies, replies) = mpsc::channel();
    let worker = Worker { commands, replies };
    let mut app = image_app(Some(Kitty {
        cell_width: 10,
        cell_height: 20,
    }));
    app.transcript_state.previous_transcript_max = usize::MAX;
    app.title_request_count = Some(3);
    app.link_state.reported_presence = Some(app.presence());
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    assert!(!draw_images(&mut app, &mut terminal).is_empty());
    assert!(draw_images(&mut app, &mut terminal).is_empty());

    app.begin_terminal_handoff(Some(&worker));
    assert!(!app.visible);
    let hidden = TuiPresenceParams {
        visible: false,
        focused_agent_id: Some("agent-a".into()),
    };
    match received.try_recv().unwrap() {
        Work::Presence(presence) => assert_eq!(presence, hidden),
        _ => panic!("handoff must send only hidden presence"),
    }
    assert_eq!(app.link_state.reported_presence, Some(hidden));
    assert_eq!(
        app.title_request_count,
        Some(3),
        "title timing is caller-owned"
    );
    assert!(draw_images(&mut app, &mut terminal).is_empty());

    app.finish_terminal_handoff();
    assert!(app.visible);
    assert_eq!(app.link_state.reported_presence, None);
    assert_eq!(
        app.title_request_count,
        Some(3),
        "title timing is caller-owned"
    );
    assert!(matches!(received.try_recv(), Err(TryRecvError::Empty)));
    let resent = String::from_utf8(draw_images(&mut app, &mut terminal)).unwrap();
    assert!(resent.starts_with("\x1b_Ga=d,d=I,i="), "{resent:?}");
    assert!(resent.contains("\x1b_Ga=T,U=1,"), "{resent:?}");
}

#[test]
fn terminal_handoff_without_worker_or_after_send_failure_stays_unreported() {
    let (commands, received) = mpsc::sync_channel(1);
    drop(received);
    let (_replies, replies) = mpsc::channel();
    let worker = Worker { commands, replies };
    for worker in [None, Some(&worker)] {
        let mut app = app();
        app.link_state.reported_presence = Some(app.presence());
        app.begin_terminal_handoff(worker);
        assert!(!app.visible);
        assert_eq!(app.link_state.reported_presence, None);
        app.finish_terminal_handoff();
        assert!(app.visible);
        assert_eq!(app.link_state.reported_presence, None);
    }
}

#[test]
fn terminal_handoff_editor_success_and_error_restore_display_and_presence() {
    for result in [Ok("edited".into()), Err("editor failed".into())] {
        let (commands, received) = mpsc::sync_channel(1);
        let (_replies, replies) = mpsc::channel();
        let worker = Worker { commands, replies };
        let mut app = image_app(Some(Kitty {
            cell_width: 10,
            cell_height: 20,
        }));
        app.transcript_state.previous_transcript_max = usize::MAX;
        app.focus = Focus::Input;
        app.editor.set_text("draft");
        app.editor_revision = 7;
        app.title_request_count = Some(2);
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        assert!(!draw_images(&mut app, &mut terminal).is_empty());
        assert!(draw_images(&mut app, &mut terminal).is_empty());
        EXTERNAL_EDITOR_RESULT.with(|slot| {
            assert!(slot.borrow().is_none());
            *slot.borrow_mut() = Some(ExternalEditorResult {
                original: "draft".into(),
                result: result.clone(),
            });
        });

        assert!(app.key_with_worker(ctrl('g'), Some(&worker)).is_none());

        EXTERNAL_EDITOR_RESULT.with(|slot| assert!(slot.borrow().is_none()));
        match received.try_recv().unwrap() {
            Work::Presence(presence) => {
                assert!(!presence.visible);
                assert_eq!(presence.focused_agent_id, Some("agent-a".into()));
            }
            _ => panic!("editor must report hidden presence"),
        }
        assert!(matches!(received.try_recv(), Err(TryRecvError::Empty)));
        assert!(app.visible && app.redraw_after_external);
        assert_eq!(app.title_request_count, None);
        assert_eq!(app.link_state.reported_presence, None);
        match result {
            Ok(text) => {
                assert_eq!(app.editor.text(), text);
                assert_eq!(app.editor_revision, 8);
            }
            Err(error) => {
                assert_eq!(app.editor.text(), "draft");
                assert_eq!(app.editor_revision, 7);
                assert_eq!(app.status, error);
            }
        }
        let resent = String::from_utf8(draw_images(&mut app, &mut terminal)).unwrap();
        assert!(resent.contains("\x1b_Ga=T,U=1,"), "{resent:?}");
    }
}

#[test]
fn scroll_into_view_handles_rows_above_in_and_below_the_view() {
    let mut scroll = 4;
    scroll_into_view(&mut scroll, 2, 3);
    assert_eq!(scroll, 2, "selection above the view becomes the first row");

    let mut scroll = 2;
    scroll_into_view(&mut scroll, 4, 3);
    assert_eq!(scroll, 2, "selection in the view does not move it");

    let mut scroll = 2;
    scroll_into_view(&mut scroll, 5, 3);
    assert_eq!(scroll, 3, "selection below the view becomes its last row");
}

#[test]
fn scroll_into_view_preserves_tree_zero_height_if_else_edges() {
    let mut scroll = 5;
    scroll_into_view(&mut scroll, 3, 0);
    assert_eq!(scroll, 3, "the above-view branch remains first");

    let mut scroll = 3;
    scroll_into_view(&mut scroll, 3, 0);
    assert_eq!(scroll, 4, "the else branch advances one past the selection");
}

#[test]
fn tree_zero_height_keeps_the_existing_selected_row_scroll_result() {
    let mut app = app();
    app.selected = Some("agent-b".into());
    app.tree_scroll = 0;
    let mut terminal = Terminal::new(TestBackend::new(80, 2)).unwrap();
    terminal
        .draw(|frame| app.draw_tree(frame, frame.area()))
        .unwrap();
    assert_eq!(app.tree_scroll, 2);
}

#[test]
fn inbox_zero_height_leaves_the_clamped_offset_unchanged() {
    let mut app = app();
    app.inbox.requests = (0..4)
        .map(|i| text_request(&i.to_string(), "agent-a"))
        .collect();
    app.inbox.inbox_scroll = usize::MAX;
    app.inbox.inbox_index = 0;
    let mut terminal = Terminal::new(TestBackend::new(80, 2)).unwrap();
    terminal
        .draw(|frame| app.draw_inbox(frame, frame.area()))
        .unwrap();
    assert_eq!(app.hit_rects.inbox_list_rect.height, 0);
    assert_eq!(app.inbox.inbox_scroll, app.inbox.requests.len());
}

#[test]
fn choices_zero_height_preserves_two_independent_if_result() {
    let mut app = app();
    app.inbox.requests = vec![request(
        "choice",
        "agent-a",
        json!({"type":"string","enum":["one","two","three"]}),
    )];
    app.inbox.choice_index = 2;
    app.inbox.choice_scroll = 0;
    let mut terminal = Terminal::new(TestBackend::new(80, 2)).unwrap();
    terminal
        .draw(|frame| app.draw_inbox(frame, frame.area()))
        .unwrap();
    assert_eq!(app.inbox.choice_scroll, 3);
}

fn header_lines(agent: &AgentRow, width: u16) -> [String; 2] {
    let app = App::default();
    let mut terminal = Terminal::new(TestBackend::new(width, 2)).unwrap();
    terminal
        .draw(|frame| app.draw_agent_header(frame, frame.area(), agent))
        .unwrap();
    std::array::from_fn(|y| {
        (0..width)
            .map(|x| terminal.backend().buffer()[(x, y as u16)].symbol())
            .collect::<String>()
            .trim()
            .to_owned()
    })
}
fn header_stats(agent: &AgentRow) -> String {
    header_lines(agent, 160)[1].clone()
}

/// Keep the transition tables below explicit for every behavioral footer kind.
fn status_kinds() -> [StatusKind; 7] {
    [
        StatusKind::Message,
        StatusKind::Connecting,
        StatusKind::Disconnected,
        StatusKind::ConfirmKill("agent-a".into()),
        StatusKind::SlashWaiting,
        StatusKind::PathChoice,
        StatusKind::PathWaiting,
    ]
}

#[test]
fn replacing_any_status_resets_its_kind_even_when_the_text_is_unchanged() {
    let mut app = app();
    for kind in status_kinds() {
        for text in [
            "",
            "Connecting",
            "Disconnected",
            SLASH_WAITING,
            PATH_CHOICE,
            PATH_WAITING,
        ] {
            app.set_status_kind(kind.clone(), text.into());
            assert_eq!(app.status_kind, kind);
            assert_eq!(app.status, text);
            app.set_status(text.into());
            assert_eq!(app.status_kind, StatusKind::Message);
            assert_eq!(app.status, text);
            assert!(!app.kill_armed(), "{kind:?}: {text}");
        }
    }
}

#[test]
fn reconnect_replaces_only_connection_status_kinds_regardless_of_wording() {
    assert_eq!(App::default().status_kind, StatusKind::Connecting);
    for kind in status_kinds() {
        let replaced = match kind {
            StatusKind::Connecting | StatusKind::Disconnected => true,
            StatusKind::Message
            | StatusKind::ConfirmKill(_)
            | StatusKind::SlashWaiting
            | StatusKind::PathChoice
            | StatusKind::PathWaiting => false,
        };
        for text in [
            "new footer wording",
            "Connecting other action",
            "Disconnected other action",
        ] {
            let mut app = app();
            app.set_status_kind(kind.clone(), text.into());
            let (tx, rx) = mpsc::channel();
            app.subscribed(Ok(Box::new(FakeSubscription(Some(rx)))));
            assert_eq!(app.status, if replaced { "Connected" } else { text });
            assert_eq!(
                app.status_kind,
                if replaced {
                    StatusKind::Message
                } else {
                    kind.clone()
                }
            );
            assert!(app.link_state.connected && app.link_state.link == Link::Up);
            assert!(app.link_state.lists_due && app.transcript_state.hydrate_due);
            drop(tx);
        }
    }
}

#[test]
fn losing_the_connection_sets_its_kind_and_preserves_the_reconnect_delay() {
    let mut app = app();
    app.key(key(' '));
    app.key(key('x'));
    let before = Instant::now();
    app.lost("new connection-loss wording".into());
    let after = Instant::now();
    assert_eq!(app.status, "new connection-loss wording");
    assert_eq!(app.status_kind, StatusKind::Disconnected);
    assert!(!app.link_state.connected && !app.kill_armed());
    assert!(
        matches!(app.link_state.link, Link::Down(at) if at >= before + RECONNECT && at <= after + RECONNECT)
    );
    app.link_state.link = Link::Subscribing;
    app.lost("another loss while reconnecting".into());
    assert_eq!(app.link_state.link, Link::Subscribing);
    assert_eq!(app.status_kind, StatusKind::Disconnected);
}

#[test]
fn rewording_a_kill_prompt_keeps_its_original_target_but_replacement_disarms_it() {
    let mut confirmed = app();
    confirmed.key(key(' '));
    confirmed.key(key('x'));
    assert_eq!(
        confirmed.status_kind,
        StatusKind::ConfirmKill("agent-a".into())
    );
    // Change only the display copy, not the active confirmation.
    confirmed.status = "Reworded confirmation".into();
    confirmed.selected = Some("agent-b".into());
    confirmed.key(key('y'));
    assert!(
        matches!(confirmed.pending, Some(Work::Stop { ref id, mode: StopMode::Kill, .. }) if id == &AgentId::from("agent-a"))
    );
    assert_eq!(confirmed.status, "Killing agent-a…");
    assert_eq!(confirmed.status_kind, StatusKind::Message);

    let mut app = app();
    app.key(key(' '));
    app.key(key('x'));
    let prompt = app.status.clone();
    app.set_status(prompt.clone());
    app.key(key('y'));
    assert_eq!(app.status, prompt);
    assert!(!app.kill_armed() && app.pending.is_none());
}

#[test]
fn input_clears_only_path_hint_kinds_regardless_of_wording() {
    for kind in status_kinds() {
        let cleared = match kind {
            StatusKind::PathChoice | StatusKind::PathWaiting => true,
            StatusKind::Message
            | StatusKind::Connecting
            | StatusKind::Disconnected
            | StatusKind::ConfirmKill(_)
            | StatusKind::SlashWaiting => false,
        };
        for text in ["reworded hint", PATH_CHOICE, PATH_WAITING] {
            let mut app = app();
            app.focus = Focus::Input;
            app.set_status_kind(kind.clone(), text.into());
            // Exercise the input handler directly: ConfirmKill normally owns
            // the key at the outer dispatcher, before input is reached.
            app.input_key(key('z'), None);
            assert_eq!(app.status, if cleared { "" } else { text });
            assert_eq!(
                app.status_kind,
                if cleared {
                    StatusKind::Message
                } else {
                    kind.clone()
                }
            );
            assert_eq!(app.editor.text(), "z");
            assert_eq!(app.editor.cursor_offset(), 1);
        }
    }
}

#[test]
fn deferred_slash_catalog_replaces_only_waiting_kinds_not_lookalike_messages() {
    for kind in status_kinds() {
        let replaced = match kind {
            StatusKind::SlashWaiting => true,
            StatusKind::Message
            | StatusKind::Connecting
            | StatusKind::Disconnected
            | StatusKind::ConfirmKill(_)
            | StatusKind::PathChoice
            | StatusKind::PathWaiting => false,
        };
        for text in ["reworded catalog wait", SLASH_WAITING] {
            let mut app = app();
            app.editor.set_text("/custom");
            app.submit_input("agent-a".into(), "/custom".into(), SendMode::Auto, 0);
            assert_eq!(app.status_kind, StatusKind::SlashWaiting);
            app.editor.set_text("/custom edited");
            app.editor_revision += 1;
            app.set_status_kind(kind.clone(), text.into());
            app.complete(Completion::Commands {
                id: "agent-a".into(),
                result: Ok(Vec::new()),
            });
            assert_eq!(
                app.status,
                if replaced {
                    "Slash commands loaded; press Enter to run"
                } else {
                    text
                }
            );
            assert_eq!(
                app.status_kind,
                if replaced {
                    StatusKind::Message
                } else {
                    kind.clone()
                }
            );
            assert_eq!(app.editor.text(), "/custom edited");
            assert!(app.pending.is_none() && app.popup.deferred_slash.is_none());
        }
    }
}

#[test]
fn rewording_a_deferred_slash_wait_still_runs_the_unchanged_command_once() {
    let mut app = app();
    app.editor.set_text("/custom");
    app.submit_input("agent-a".into(), "/custom".into(), SendMode::FollowUp, 0);
    app.status = "Reworded catalog wait".into();
    app.complete(Completion::Commands {
        id: "agent-a".into(),
        result: Ok(Vec::new()),
    });
    assert!(
        matches!(app.pending, Some(Work::Send { ref text, mode: SendMode::FollowUp, revision: 0, .. }) if text == "/custom")
    );
    assert_eq!(app.status_kind, StatusKind::Message);
    assert_eq!(app.editor.text(), "/custom");
    assert!(app.popup.deferred_slash.is_none());
}

#[test]
fn terminal_dispatch_leader_key_is_unbound() {
    let mut app = app();
    app.key(key(' '));
    let action = app.key(key('d'));

    assert_eq!(app.status, "Unknown leader key");
    assert!(action.is_none());
}

#[test]
fn backspace_press_repeat_and_release_use_common_dispatch_in_prompt_and_inbox() {
    for inbox in [false, true] {
        for (code, modifiers) in [
            (CrosstermKeyCode::Backspace, KeyModifiers::NONE),
            (CrosstermKeyCode::Char('h'), KeyModifiers::CONTROL),
        ] {
            let mut app = app();
            if inbox {
                app.inbox.requests = vec![text_request("A", "agent-a")];
                app.open_inbox();
                app.inbox.inbox_editor.set_text("abcdef");
            } else {
                app.focus = Focus::Input;
                app.editor.set_text("abcdef");
            }
            let revision = if inbox {
                app.inbox.inbox_revision
            } else {
                app.editor_revision
            };
            for (kind, expected) in [
                (KeyEventKind::Press, "abcde"),
                (KeyEventKind::Repeat, "abcd"),
                (KeyEventKind::Repeat, "abc"),
                (KeyEventKind::Release, "abc"),
            ] {
                app.key(KeyEvent::new_with_kind(code, modifiers, kind));
                let text = if inbox {
                    app.inbox.inbox_editor.text()
                } else {
                    app.editor.text()
                };
                assert_eq!(text, expected, "inbox={inbox}, {code:?}, {kind:?}");
                assert!(app.pending.is_none());
            }
            assert_eq!(
                if inbox {
                    app.inbox.inbox_revision
                } else {
                    app.editor_revision
                },
                revision + 3,
                "only Press/Repeat mutate the draft"
            );
        }
    }
}

#[test]
fn release_events_do_not_reach_shortcuts_or_change_focus() {
    let mut app = app();
    for event in [key('q'), key('i'), ctrl('c')] {
        app.key(KeyEvent {
            kind: KeyEventKind::Release,
            ..event
        });
        assert!(!app.quit);
        assert!(app.focus == Focus::Tree);
        assert!(app.pending.is_none());
    }
}

#[test]
fn queued_agents_are_visible_as_queued_in_the_tree() {
    let mut app = app();
    app.agents[0].lifecycle = Lifecycle::Queued;
    app.agents[0].status = RunStatus::Starting;
    let rendered = screen(&mut app, 160, 35);
    let tree = rendered
        .lines()
        .find(|line| line.contains("agent-a") && line.contains("queued"));
    assert!(tree.is_some(), "{rendered}");
}

#[test]
fn spinner_tracks_selected_or_director_work_and_excludes_queued_or_settled_rows() {
    let mut app = app();
    for status in [
        RunStatus::Starting,
        RunStatus::Thinking,
        RunStatus::Tool,
        RunStatus::Compacting,
        RunStatus::Retrying,
    ] {
        let mut active = row("agent-a");
        active.status = status;
        app.notify(Notification::Row(active));
        assert!(app.spinner_active(), "active {status:?} should spin");
    }
    let mut starting = row("agent-a");
    starting.lifecycle = Lifecycle::Starting;
    starting.status = RunStatus::Starting;
    app.notify(Notification::Row(starting));
    assert!(app.spinner_active(), "starting lifecycle should spin");

    for status in [
        RunStatus::Idle,
        RunStatus::WaitingInput,
        RunStatus::Error,
        RunStatus::RateLimited,
    ] {
        let mut settled = row("agent-a");
        settled.status = status;
        app.notify(Notification::Row(settled));
        assert!(!app.spinner_active(), "settled {status:?} must not spin");
    }

    let mut queued = row("agent-a");
    queued.lifecycle = Lifecycle::Queued;
    queued.status = RunStatus::Starting;
    app.notify(Notification::Row(queued));
    assert!(!app.spinner_active(), "capacity-queued rows must not spin");

    for lifecycle in [
        Lifecycle::Parked { auto: None },
        Lifecycle::Stopped(demi_protocol::agent::StopReason::User),
        Lifecycle::Exited,
        Lifecycle::Interrupted { reason: None },
        Lifecycle::Failed {
            message: "failed".into(),
        },
        Lifecycle::Attached,
    ] {
        let mut terminal = row("agent-a");
        terminal.lifecycle = lifecycle;
        terminal.status = RunStatus::Thinking;
        app.notify(Notification::Row(terminal));
        assert!(!app.spinner_active(), "non-running lifecycle must not spin");
    }

    let mut busy_other = row("agent-b");
    busy_other.status = RunStatus::Thinking;
    app.notify(Notification::Row(busy_other));
    assert!(!app.spinner_active(), "unfocused busy rows must not spin");
    app.selected = Some("agent-b".into());
    assert!(
        app.spinner_active(),
        "switching focus follows the active row"
    );

    // The director's work shows whichever agent is focused.
    let mut director = row("agent-a");
    director.role = Role::Director;
    director.status = RunStatus::Tool;
    app.notify(Notification::Row(director));
    app.notify(Notification::Row(row("agent-b")));
    assert!(
        app.spinner_active(),
        "a working director spins while unfocused"
    );
}

#[test]
fn spinner_throbber_and_mail_lead_the_footer_at_every_width() {
    let mut app = app();
    app.agents[0].status = RunStatus::Thinking;
    app.set_status("Message accepted".into());
    for width in [40, 120] {
        let rendered = screen(&mut app, width, 12);
        let header = rendered.lines().next().expect("header");
        let footer = rendered.lines().last().expect("footer");
        assert!(!header.contains('⠋') && !header.contains('✉'), "{header}");
        assert!(footer.starts_with("⠋ ✉ Message accepted"), "{footer}");
    }
}

#[test]
fn spinner_covers_pending_send_then_active_status_until_settled() {
    let mut app = app();
    app.submit_input(
        "agent-a".into(),
        "work for the director".into(),
        SendMode::Auto,
        0,
    );
    assert!(matches!(app.pending, Some(Work::Send { .. })));
    assert!(app.spinner_active(), "pending Work::Send should animate");
    let footer = screen(&mut app, 160, 35)
        .lines()
        .last()
        .expect("footer")
        .to_owned();
    assert!(footer.starts_with("⠋ "), "{footer}");
    assert!(
        footer.contains("Action pending; draft retained"),
        "{footer}"
    );

    let mut thinking = row("agent-a");
    thinking.status = RunStatus::Thinking;
    app.notify(Notification::Row(thinking));
    app.complete(Completion::Sent {
        id: "agent-a".into(),
        revision: 0,
        result: Ok(()),
    });
    assert!(
        app.spinner_active(),
        "the acknowledgment is not turn completion"
    );
    let footer = screen(&mut app, 160, 35)
        .lines()
        .last()
        .expect("footer")
        .to_owned();
    assert!(SPINNER_FRAMES.iter().any(|frame| footer.starts_with(frame)));
    assert!(footer.contains("Message accepted"), "{footer}");

    app.notify(Notification::Row(row("agent-a")));
    assert!(!app.spinner_active(), "Idle settles the active turn");
}

#[test]
fn spinner_send_failure_and_connection_loss_clear_feedback_without_changing_errors() {
    let mut app = app();
    app.editor.set_text("keep this draft");
    app.submit_input(
        "agent-a".into(),
        "keep this draft".into(),
        SendMode::Auto,
        0,
    );
    assert!(app.spinner_active());
    app.complete(Completion::Sent {
        id: "agent-a".into(),
        revision: 0,
        result: Err("send failed".into()),
    });
    assert!(!app.spinner_active());
    assert!(
        app.status.starts_with("Error: send failed"),
        "{}",
        app.status
    );
    assert!(app.editor.text().contains("keep this draft"));

    let mut busy = row("agent-a");
    busy.status = RunStatus::Thinking;
    app.notify(Notification::Row(busy));
    assert!(app.spinner_active());
    app.lost("Disconnected: test; reconnecting…".into());
    assert!(
        !app.spinner_active(),
        "stale busy rows stop on connection loss"
    );
}

#[test]
fn spinner_ticks_at_fixed_intervals_and_is_inert_when_idle_or_snapshot_stale() {
    let start = Instant::now();
    let mut app = app();
    app.dirty = false;
    assert!(!app.tick_spinner(start));
    assert!(!app.dirty, "an idle tick must not request redraw");

    app.agents[0].status = RunStatus::Thinking;
    assert!(app.spinner_active());
    assert!(!app.tick_spinner(start));
    assert_eq!(app.spinner_glyph(), Some("⠋"));
    assert!(!app.tick_spinner(start + Duration::from_millis(99)));
    assert!(app.tick_spinner(start + Duration::from_millis(100)));
    assert_eq!(app.spinner_glyph(), Some("⠙"));

    app.link_state.lists_due = true;
    assert!(!app.spinner_active(), "a reconnect waits for its new list");
    app.link_state.lists_due = false;
    app.link_state.snapshot_inflight = true;
    assert!(!app.spinner_active(), "old active rows are stale in flight");
    app.link_state.snapshot_inflight = false;
    assert!(app.spinner_active());
}

#[test]
fn inbox_refresh_preserves_identity_across_reordering_and_resets_on_removal() {
    let mut app = app();
    let a = text_request("A", "agent-a");
    let b = text_request("B", "agent-b");
    app.inbox.requests = vec![a.clone(), b.clone()];
    app.open_inbox();
    app.paste("draft for A");
    let draft = app.inbox.inbox_editor.text();
    app.inbox.requests = vec![b.clone(), a];
    app.clamp_inbox();
    assert_eq!(app.inbox.inbox_index, 1);
    assert_eq!(app.inbox.inbox_editor.text(), draft);
    app.inbox.requests = vec![b];
    app.clamp_inbox();
    assert_eq!(app.inbox.inbox_request, Some("B".into()));
    assert_eq!(app.inbox.inbox_editor.text(), "default-B");
    app.answer_inbox(false);
    let Some(Work::Respond { id, response, .. }) = app.pending else {
        panic!("no answer")
    };
    assert_eq!(id, RequestId::from("B"));
    assert_eq!(
        serde_json::to_value(response).unwrap()["response"]["content"]["answer"],
        "default-B"
    );
}

#[test]
fn inbox_list_rows_render_request_messages_without_materializing_forms() {
    let mut app = app();
    app.inbox.requests = vec![request(
        "A",
        "agent-a",
        json!({"type":"string","default":"unused form"}),
    )];
    app.hit_rects.narrow = true;
    let mut terminal = Terminal::new(TestBackend::new(80, 12)).unwrap();
    terminal
        .draw(|frame| {
            let area = frame.area();
            app.draw_inbox(frame, area);
        })
        .unwrap();

    let buffer = terminal.backend().buffer();
    let rendered = (0..12)
        .map(|y| (0..80).map(|x| buffer[(x, y)].symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(rendered.contains("question-A"), "{rendered}");
    assert_eq!(app.inbox.selected_form_cache.conversions.get(), 0);
}

#[test]
fn selected_form_cache_reuses_only_an_identical_full_request() {
    let cache = SelectedFormCache::default();
    let original = request(
        "same-id",
        "agent-a",
        json!({"type":"string","default":"original"}),
    );
    let first = cache.get(&original);
    let repeated = cache.get(&original);
    assert!(Arc::ptr_eq(&first, &repeated));
    assert_eq!(cache.conversions.get(), 1);

    let changed = updated_request(
        &original,
        "changed prompt",
        json!({"type":"string","default":"changed"}),
    );
    let refreshed = cache.get(&changed);
    assert!(!Arc::ptr_eq(&first, &refreshed));
    assert_eq!(refreshed.message, "changed prompt");
    assert_eq!(refreshed.initial_text.as_deref(), Some("changed"));
    assert_eq!(cache.conversions.get(), 2);
}

#[test]
fn inbox_same_id_snapshot_refreshes_form_without_resetting_selection_or_draft() {
    let mut app = app();
    let snapshot = |requests| Snapshot {
        agents: vec![row("agent-a"), row("agent-b")],
        requests,
        ..Snapshot::default()
    };
    let original = request(
        "same-id",
        "agent-a",
        json!({"type":"string","default":"initial default"}),
    );
    app.apply_snapshot(Ok(snapshot(vec![original.clone()])));
    app.open_inbox();
    app.paste("unfinished draft");
    let request_id = app.inbox.inbox_request.clone();
    let draft = app.inbox.inbox_editor.text();
    let revision = app.inbox.inbox_revision;
    assert_eq!(
        app.selected_form().unwrap().initial_text.as_deref(),
        Some("initial default")
    );
    assert_eq!(app.inbox.selected_form_cache.conversions.get(), 1);

    let changed = updated_request(
        &original,
        "updated question",
        json!({"type":"string","default":"updated default"}),
    );
    app.apply_snapshot(Ok(snapshot(vec![changed])));
    let form = app.selected_form().unwrap();
    assert_eq!(form.message, "updated question");
    assert_eq!(form.initial_text.as_deref(), Some("updated default"));
    assert_eq!(app.inbox.selected_form_cache.conversions.get(), 2);
    assert_eq!(app.inbox.inbox_index, 0);
    assert_eq!(app.inbox.inbox_request, request_id);
    assert_eq!(app.inbox.inbox_editor.text(), draft);
    assert_eq!(app.inbox.inbox_revision, revision);
}

#[test]
fn inbox_same_id_snapshot_preserves_choice_index_and_answers_refreshed_choice() {
    let mut app = app();
    let snapshot = |requests| Snapshot {
        agents: vec![row("agent-a"), row("agent-b")],
        requests,
        ..Snapshot::default()
    };
    let original = request(
        "choice-id",
        "agent-a",
        json!({"type":"string","enum":["red","blue"]}),
    );
    app.apply_snapshot(Ok(snapshot(vec![original.clone()])));
    app.open_inbox();
    app.inbox.choice_index = 1;
    let revision = app.inbox.inbox_revision;

    let changed = updated_request(
        &original,
        "updated choices",
        json!({"type":"string","enum":["green","amber"]}),
    );
    app.apply_snapshot(Ok(snapshot(vec![changed])));
    let form = app.selected_form().unwrap();
    assert_eq!(form.message, "updated choices");
    assert_eq!(form.choices[1].label, "amber");
    assert_eq!(app.inbox.choice_index, 1);
    assert_eq!(app.inbox.inbox_revision, revision);

    app.answer_inbox(false);
    let Some(Work::Respond { response, .. }) = app.pending else {
        panic!("no answer")
    };
    assert_eq!(
        serde_json::to_value(response).unwrap()["response"]["content"]["answer"],
        "amber"
    );
}

#[test]
fn interaction_close_and_row_removal_evict_selected_form_cache() {
    let mut app = app();
    let original = text_request("same-id", "agent-a");
    app.inbox.requests = vec![original.clone()];
    app.open_inbox();
    assert!(app.inbox.selected_form_cache.entry.borrow().is_some());

    // A duplicate open invalidates only the matching converted form.
    app.notify(opened(original.clone(), 1));
    assert!(app.inbox.selected_form_cache.entry.borrow().is_none());
    assert_eq!(
        app.inbox.requests.as_slice(),
        std::slice::from_ref(&original)
    );
    app.selected_form();
    assert_eq!(app.inbox.selected_form_cache.conversions.get(), 2);

    app.notify(closed("same-id", 2));
    assert!(app.inbox.requests.is_empty());
    assert!(app.inbox.selected_form_cache.entry.borrow().is_none());

    // Reusing the closed ID with new body content cannot reuse its old form.
    let reopened = updated_request(
        &original,
        "reopened question",
        json!({"type":"string","default":"reopened default"}),
    );
    app.notify(opened(reopened.clone(), 3));
    let form = app.selected_form().unwrap();
    assert_eq!(form.message, "reopened question");
    assert_eq!(form.initial_text.as_deref(), Some("reopened default"));

    app.notify(Notification::RowRemoved(demi_protocol::daemon::IdParams {
        id: "agent-a".into(),
    }));
    assert!(app.inbox.requests.is_empty());
    assert!(app.inbox.selected_form_cache.entry.borrow().is_none());
}

#[test]
fn inbox_snapshot_and_pushes_clamp_selection_without_spurious_redraws() {
    let mut app = app();
    let snapshot = |requests| Snapshot {
        agents: vec![row("agent-a"), row("agent-b")],
        requests,
        ..Snapshot::default()
    };
    app.apply_snapshot(Ok(snapshot(vec![
        text_request("A", "agent-a"),
        text_request("B", "agent-b"),
    ])));
    app.open_inbox();
    app.paste("draft for A");
    let draft = app.inbox.inbox_editor.text();
    app.dirty = false;
    app.apply_snapshot(Ok(snapshot(app.inbox.requests.clone())));
    assert!(!app.dirty, "an identical snapshot must not redraw");
    assert_eq!(app.inbox.inbox_editor.text(), draft);

    app.apply_snapshot(Ok(snapshot(vec![text_request("B", "agent-b")])));
    assert!(std::mem::take(&mut app.dirty));
    assert_eq!(app.inbox.inbox_request, Some("B".into()));
    assert_eq!(app.inbox.inbox_editor.text(), "default-B");
    app.paste(" draft for B");
    let draft = app.inbox.inbox_editor.text();
    let mut earlier = text_request("C", "agent-a");
    earlier.created_at = demi_protocol::ids::Timestamp(0);
    app.notify(opened(earlier.clone(), 1));
    assert!(std::mem::take(&mut app.dirty));
    assert_eq!(
        app.inbox.inbox_index, 1,
        "insertion preserves selected identity"
    );
    assert_eq!(app.inbox.inbox_editor.text(), draft);
    app.notify(opened(earlier, 2));
    assert!(!app.dirty, "a duplicate open must not redraw");

    app.notify(closed("B", 3));
    assert!(std::mem::take(&mut app.dirty));
    assert_eq!(app.inbox.inbox_index, 0);
    assert_eq!(app.inbox.inbox_request, Some("C".into()));
    assert_eq!(app.inbox.inbox_editor.text(), "default-C");
    app.notify(closed("B", 4));
    assert!(!app.dirty, "a duplicate close must not redraw");

    app.notify(Notification::RowRemoved(demi_protocol::daemon::IdParams {
        id: "agent-a".into(),
    }));
    assert!(app.dirty);
    assert_eq!(app.inbox.inbox_index, 0);
    assert!(app.inbox.inbox_request.is_none());
    assert!(app.inbox.inbox_editor.text().is_empty());
}

#[test]
fn snapshot_request_accounting_replays_buffered_events_against_the_saved_baseline() {
    let mut app = app();
    let snapshot = |requests| Snapshot {
        agents: vec![row("agent-a"), row("agent-b")],
        requests,
        ..Snapshot::default()
    };
    let baseline = text_request("baseline", "agent-a");
    app.apply_snapshot(Ok(snapshot(vec![baseline.clone()])));
    assert!(
        !app.inbox.bell,
        "startup requests establish the baseline silently"
    );
    assert_eq!(
        app.inbox.known_requests,
        Some(HashSet::from([RequestId::from("baseline")]))
    );

    let (notes, feed) = mpsc::sync_channel(16);
    app.link_state.feed = Some(feed);
    app.link_state.snapshot_inflight = true;
    notes
        .send(Feed::Note(opened(text_request("transient", "agent-b"), 1)))
        .unwrap();
    notes.send(Feed::Note(closed("transient", 2))).unwrap();
    app.drain_feed();
    assert_eq!(app.link_state.snapshot_notifications.len(), 2);
    assert_eq!(
        app.inbox.known_requests,
        Some(HashSet::from([RequestId::from("baseline")]))
    );
    app.apply_snapshot(Ok(snapshot(vec![baseline.clone()])));
    assert_eq!(
        app.inbox.requests.as_slice(),
        std::slice::from_ref(&baseline)
    );
    assert!(
        !app.inbox.bell,
        "an open/close pair during the fetch does not ring"
    );

    // A repeated snapshot neither rings nor forgets the established baseline.
    app.apply_snapshot(Ok(snapshot(vec![baseline.clone()])));
    assert!(!app.inbox.bell);
    assert_eq!(
        app.inbox.known_requests,
        Some(HashSet::from([RequestId::from("baseline")]))
    );

    let surviving = text_request("surviving", "agent-b");
    app.link_state.snapshot_inflight = true;
    notes
        .send(Feed::Note(opened(surviving.clone(), 3)))
        .unwrap();
    app.drain_feed();
    app.apply_snapshot(Ok(snapshot(vec![baseline.clone(), surviving.clone()])));
    assert!(
        std::mem::take(&mut app.inbox.bell),
        "a new surviving request rings"
    );
    assert_eq!(app.inbox.requests, [baseline.clone(), surviving.clone()]);

    app.apply_snapshot(Ok(snapshot(vec![baseline.clone(), surviving.clone()])));
    assert!(
        !app.inbox.bell,
        "a repeated snapshot deduplicates the request"
    );

    let focused = text_request("focused", "agent-a");
    app.apply_snapshot(Ok(snapshot(vec![baseline, surviving, focused.clone()])));
    assert!(
        !app.inbox.bell,
        "the focused agent's new request is suppressed"
    );
    assert!(
        app.inbox
            .requests
            .iter()
            .any(|request| request.id == focused.id)
    );
}

#[test]
fn inbox_interrupt_targets_request_agent_and_cancel_is_unambiguous() {
    for narrow in [false, true] {
        let mut app = app();
        app.inbox.requests = vec![text_request("B", "agent-b")];
        app.open_inbox();
        app.hit_rects.narrow = narrow;
        app.inbox.inbox_detail_open = narrow;
        app.key(ctrl('c'));
        assert!(
            matches!(app.pending.take(), Some(Work::Interrupt(id)) if id == AgentId::from("agent-b"))
        );
        app.mutation_pending = false;
        let revision = app.inbox.inbox_revision;
        for ch in "[]x".chars() {
            app.key(key(ch));
        }
        assert_eq!(app.inbox.inbox_editor.text(), "default-B[]x");
        assert_eq!(app.inbox.inbox_revision, revision + 3);
        assert_eq!(app.inbox.inbox_request, Some("B".into()));
        assert!(app.pending.is_none());
        app.key(ctrl('x'));
        let Some(Work::Respond {
            id,
            response,
            revision: sent_revision,
        }) = app.pending
        else {
            panic!("no cancel")
        };
        assert_eq!(id, RequestId::from("B"));
        assert_eq!(sent_revision, revision + 3);
        assert_eq!(
            serde_json::to_value(response).unwrap()["response"]["action"],
            "cancel"
        );
    }
}

#[test]
fn interrupt_returns_cleared_queue_to_the_draft() {
    let mut app = app();
    app.complete(Completion::Interrupted {
        id: "agent-a".into(),
        result: Ok(vec!["first".into(), "second".into()]),
    });
    assert_eq!(app.editor.text(), "first\n\nsecond");
    app.editor.set_text("my draft\n");
    app.complete(Completion::Interrupted {
        id: "agent-a".into(),
        result: Ok(vec!["third".into()]),
    });
    assert_eq!(
        app.editor.text(),
        "third\n\nmy draft\n",
        "queued first, as in Pi"
    );
    assert!(app.status.contains("1 queued message"), "{}", app.status);
    app.complete(Completion::Interrupted {
        id: "agent-a".into(),
        result: Ok(vec![]),
    });
    assert_eq!(
        app.editor.text(),
        "third\n\nmy draft\n",
        "queued first, as in Pi"
    );
    app.editor.set_text("keep trailing spaces  ");
    app.complete(Completion::Interrupted {
        id: "agent-a".into(),
        result: Ok(vec!["fourth".into()]),
    });
    assert_eq!(app.editor.text(), "fourth\n\nkeep trailing spaces  ");
}

#[test]
fn delayed_interrupt_queue_stays_with_origin_across_switch_and_enter() {
    let mut app = App {
        agents: vec![row("w1"), row("w2")],
        selected: Some("w1".into()),
        editor_agent: Some("w1".into()),
        link_state: LinkState {
            connected: true,
            ..LinkState::default()
        },
        ..App::default()
    };
    app.focus = Focus::Input;
    app.paste("draft for w1");
    app.key(ctrl('c'));
    assert!(matches!(app.pending.take(), Some(Work::Interrupt(id)) if id == AgentId::from("w1")));

    app.focus = Focus::Tree;
    app.key(key('j'));
    assert_eq!(app.selected, Some("w2".into()));
    app.focus = Focus::Input;
    app.paste("draft for w2");

    app.complete(Completion::Interrupted {
        id: "w1".into(),
        result: Ok(vec!["queued for w1".into()]),
    });
    assert_eq!(app.editor.text(), "draft for w2");
    assert!(app.status.contains("w1"), "{}", app.status);
    assert!(
        app.pending.is_none(),
        "queue restoration must not auto-send"
    );

    app.key(code(CrosstermKeyCode::Enter));
    let Some(Work::Send { id, text, .. }) = app.pending.take() else {
        panic!("Enter did not send the current agent's draft")
    };
    assert_eq!(id, AgentId::from("w2"));
    assert_eq!(text, "draft for w2");

    app.focus = Focus::Tree;
    app.key(key('k'));
    app.sync_editor_agent();
    assert_eq!(app.selected, Some("w1".into()));
    assert_eq!(app.editor.text(), "queued for w1\n\ndraft for w1");
}

#[test]
fn pushed_selection_change_keeps_late_send_and_queue_results_with_their_agent() {
    let mut app = app();
    app.editor.set_text("sent from a");
    let revision = app.editor_revision;
    app.notify(Notification::RowRemoved(demi_protocol::daemon::IdParams {
        id: "agent-a".into(),
    }));
    assert_eq!(app.selected, Some("agent-b".into()));
    assert_eq!(app.editor_agent, app.selected);
    assert_eq!(app.editor.text(), "");
    app.focus = Focus::Input;
    app.paste("draft for b");

    app.complete(Completion::Sent {
        id: "agent-a".into(),
        revision,
        result: Ok(()),
    });
    assert_eq!(app.editor.text(), "draft for b");
    assert_eq!(app.drafts[&AgentId::from("agent-a")].text, "");
    app.complete(Completion::Interrupted {
        id: "agent-a".into(),
        result: Ok(vec!["queued for a".into()]),
    });
    assert_eq!(app.editor.text(), "draft for b");
    assert_eq!(app.drafts[&AgentId::from("agent-a")].text, "queued for a");
}

#[test]
fn inbox_interrupt_queue_returns_to_the_request_agents_draft() {
    let mut app = app();
    app.inbox.requests = vec![text_request("B", "agent-b")];
    app.open_inbox();
    app.key(ctrl('c'));
    assert!(
        matches!(app.pending.take(), Some(Work::Interrupt(id)) if id == AgentId::from("agent-b"))
    );

    app.complete(Completion::Interrupted {
        id: "agent-b".into(),
        result: Ok(vec!["queued for agent-b".into()]),
    });
    assert_eq!(app.editor.text(), "");
    assert!(app.status.contains("agent-b"), "{}", app.status);

    app.selected = Some("agent-b".into());
    app.sync_editor_agent();
    assert_eq!(app.editor.text(), "queued for agent-b");
}

#[test]
fn x_cancels_choices_but_remains_literal_in_text() {
    let mut app = app();
    app.inbox.requests = vec![request("A", "agent-a", json!({"type":"boolean"}))];
    app.open_inbox();
    app.key(key('x'));
    assert!(matches!(app.pending, Some(Work::Respond { .. })));
    assert!(app.mutation_pending);
}

#[test]
fn inbox_editor_pending_replace_consumes_question_mark_before_global_help() {
    for narrow in [false, true] {
        let mut app = app();
        app.inbox.requests = vec![text_request("A", "agent-a")];
        app.open_inbox();
        app.hit_rects.narrow = narrow;
        app.inbox.inbox_detail_open = narrow;
        let revision = app.inbox.inbox_revision;

        for key_event in [
            code(CrosstermKeyCode::Esc),
            key('g'),
            key('h'),
            key('r'),
            key('?'),
            key('Z'),
        ] {
            app.key(key_event);
        }

        assert!(!app.popup.help);
        assert_eq!(app.focus, Focus::Inbox);
        assert_eq!(app.inbox.inbox_detail_open, narrow);
        assert_eq!(app.inbox.inbox_editor.text(), "?efault-A");
        assert_eq!(app.inbox.inbox_revision, revision + 1);
        assert!(app.pending.is_none());
    }
}

#[test]
fn input_navigation_uses_the_rendered_width_and_cursor_row() {
    let mut app = app();
    app.focus = Focus::Input;
    app.editor = Editor::new("abcdefghij");
    let mut terminal = Terminal::new(TestBackend::new(12, 20)).unwrap();

    // Draw installs the actual text width (12 outer columns minus two borders
    // and the cursor-reserved column) before the next key is routed.
    terminal.draw(|frame| app.draw(frame)).unwrap();
    app.key(code(CrosstermKeyCode::Up));
    assert_eq!(app.editor.cursor_offset(), 1);

    terminal.draw(|frame| app.draw(frame)).unwrap();
    let cursor = terminal.backend_mut().get_cursor_position().unwrap();
    assert_eq!(cursor.x, app.hit_rects.input_rect.x + 2);
    assert_eq!(cursor.y, app.hit_rects.input_rect.y + 1);
}

#[test]
fn up_in_a_wrapped_draft_moves_a_visual_row_even_with_history() {
    let mut app = app();
    app.focus = Focus::Input;
    app.editor.set_text("sent");
    app.editor_revision += 1;
    app.key(code(CrosstermKeyCode::Enter));
    assert!(matches!(app.pending.take(), Some(Work::Send { .. })));
    app.mutation_pending = false;
    app.editor = Editor::new("abcdefghij");
    let mut terminal = Terminal::new(TestBackend::new(12, 20)).unwrap();

    terminal.draw(|frame| app.draw(frame)).unwrap();
    app.key(code(CrosstermKeyCode::Up));
    assert_eq!(app.editor.text(), "abcdefghij", "a draft is not replaced");
    assert_eq!(app.editor.cursor_offset(), 1);
    app.key(code(CrosstermKeyCode::Down));
    assert_eq!(app.editor.cursor_offset(), 10);
}

#[test]
fn inbox_text_navigation_uses_the_rendered_editor_width() {
    let mut app = app();
    app.inbox.requests = vec![text_request("A", "agent-a")];
    app.open_inbox();
    app.inbox.inbox_editor =
        Editor::new("abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789");
    let mut terminal = Terminal::new(TestBackend::new(40, 24)).unwrap();

    terminal.draw(|frame| app.draw(frame)).unwrap();
    let end = app.inbox.inbox_editor.text().len();
    app.key(code(CrosstermKeyCode::Up));
    assert!(
        app.inbox.inbox_editor.cursor_offset() < end,
        "Up follows the editor's rendered wrap width"
    );
}

#[test]
fn paste_never_sends_or_dispatches_editor_commands_in_any_mode() {
    for normal in [false, true] {
        let mut app = app();
        app.focus = Focus::Input;
        app.editor = Editor::new("PRIVATE DRAFT");
        if normal {
            app.key(code(CrosstermKeyCode::Esc));
            assert_eq!(app.editor.mode(), demi_editor::Mode::Normal);
            assert_eq!(app.focus, Focus::Input);
        }
        app.paste("%diINJECTED\r\n\u{1b}q");
        let pasted = "%diINJECTED\n\u{1b}q";
        assert_eq!(app.editor.text().replacen(pasted, "", 1), "PRIVATE DRAFT");
        assert!(!app.mutation_pending);
        assert!(!app.quit);
        app.inbox.requests = vec![text_request("A", "agent-a")];
        app.open_inbox();
        app.paste("[]x\r\n");
        assert!(app.inbox.inbox_editor.text().ends_with("[]x\n"));
        assert!(!app.mutation_pending);
    }
}

#[test]
fn ignored_input_keys_fall_through_shared_host_routing() {
    let mut app = app();
    app.focus = Focus::Input;
    app.key(code(CrosstermKeyCode::Esc));
    app.key(key(' '));
    assert!(app.leader_deadline.is_some());
    app.key(key('r'));
    assert_eq!(app.focus, Focus::Inbox);
}

#[test]
fn leader_metadata_has_unique_triggers_and_every_action_in_display_order() {
    let actual: Vec<_> = LEADER
        .iter()
        .map(|binding| (binding.trigger, binding.action))
        .collect();
    assert_eq!(
        actual,
        [
            ((CrosstermKeyCode::Char('a'), false), LeaderAction::Attach),
            ((CrosstermKeyCode::Char('r'), false), LeaderAction::Inbox),
            ((CrosstermKeyCode::Char('s'), false), LeaderAction::Park),
            ((CrosstermKeyCode::Char('x'), false), LeaderAction::Kill),
            ((CrosstermKeyCode::Char('R'), false), LeaderAction::Resume),
            ((CrosstermKeyCode::Char('r'), true), LeaderAction::ResumeAll),
            ((CrosstermKeyCode::Char('?'), false), LeaderAction::Help),
        ]
    );
    for (index, (trigger, action)) in actual.iter().enumerate() {
        assert!(!actual[..index].iter().any(|(t, _)| t == trigger));
        assert!(!actual[..index].iter().any(|(_, a)| a == action));
    }
}

#[test]
fn leader_modifier_and_unknown_key_boundaries_are_literal_not_table_derived() {
    // All combinations of Shift, Control, Alt, Super, Hyper and Meta. Exercise
    // leader_key itself: global ctrl+c/alt+up routing has higher precedence.
    for bits in 0..64 {
        let modifiers = KeyModifiers::from_bits(bits).unwrap();
        for code in "arsxR?dASXcyzh "
            .chars()
            .map(CrosstermKeyCode::Char)
            .chain([
                CrosstermKeyCode::Enter,
                CrosstermKeyCode::Esc,
                CrosstermKeyCode::Up,
                CrosstermKeyCode::F(1),
            ])
        {
            let mut app = app();
            app.agents[1].lifecycle = Lifecycle::Interrupted { reason: None };
            let event = KeyEvent::new(code, modifiers);
            let action = app.leader_key(event);
            let control = modifiers.contains(KeyModifiers::CONTROL);
            assert_eq!(
                action,
                if !control && code == CrosstermKeyCode::Char('a') {
                    Some(HostAction::Attach("agent-a".into()))
                } else {
                    None
                },
                "{event:?}"
            );
            assert_eq!(
                app.popup.help,
                !control && code == CrosstermKeyCode::Char('?')
            );
            assert_eq!(
                app.focus == Focus::Inbox,
                !control && code == CrosstermKeyCode::Char('r')
            );
            assert_eq!(
                app.kill_armed(),
                !control && code == CrosstermKeyCode::Char('x')
            );
            match (code, control) {
                (CrosstermKeyCode::Char('s'), false) => {
                    assert!(
                        matches!(app.pending, Some(Work::Stop {
                        ref id, mode: StopMode::Park, before: Some(Lifecycle::Running),
                    }) if id == &AgentId::from("agent-a")),
                        "{event:?}"
                    );
                    assert_eq!(app.status, "Parking agent-a…");
                }
                (CrosstermKeyCode::Char('R'), false) => {
                    assert!(matches!(app.pending, Some(Work::Resume(ref ids))
                        if ids == &[AgentId::from("agent-a")]));
                    assert_eq!(app.status, "Resuming agent-a…");
                }
                (CrosstermKeyCode::Char('r'), true) => {
                    assert!(matches!(app.pending, Some(Work::Resume(ref ids))
                        if ids == &[AgentId::from("agent-b")]));
                    assert_eq!(app.status, "Resuming 1 interrupted agent(s)…");
                }
                (CrosstermKeyCode::Char('a' | 'r' | 'x' | '?'), false) => {
                    assert!(app.pending.is_none());
                    assert!(!app.mutation_pending);
                }
                _ => {
                    assert_eq!(app.status, "Unknown leader key", "{event:?}");
                    assert!(app.pending.is_none());
                    assert!(!app.mutation_pending);
                }
            }
        }
    }
}

#[test]
fn leader_press_repeat_release_and_selection_route_in_every_pane() {
    for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
        for focus in [Focus::Tree, Focus::Transcript, Focus::Input, Focus::Inbox] {
            for ch in ['a', 's', 'x', 'R'] {
                let mut app = app();
                app.inbox.requests = vec![request("A", "agent-a", json!({"type":"boolean"}))];
                app.agents[1].lifecycle = Lifecycle::Parked { auto: None };
                app.key(KeyEvent {
                    kind: KeyEventKind::Release,
                    ..key(' ')
                });
                assert!(app.leader_deadline.is_none());
                app.key(KeyEvent { kind, ..key(' ') });
                let deadline = app.leader_deadline;
                assert!(deadline.is_some());
                app.focus = focus;
                app.selected = Some("agent-b".into());
                assert_eq!(
                    app.key(KeyEvent {
                        kind: KeyEventKind::Release,
                        ..key(ch)
                    }),
                    None
                );
                assert_eq!(app.leader_deadline, deadline);
                assert!(app.pending.is_none() && !app.kill_armed());
                let action = app.key(KeyEvent { kind, ..key(ch) });
                assert!(app.leader_deadline.is_none());
                assert_eq!(
                    action,
                    if ch == 'a' {
                        Some(HostAction::Attach("agent-b".into()))
                    } else {
                        None
                    }
                );
                if ch == 'x' {
                    assert_eq!(app.status_kind, StatusKind::ConfirmKill("agent-b".into()));
                    assert_eq!(
                        app.status,
                        "Kill agent-b? It ends the process now. y confirms; any other key cancels"
                    );
                    assert!(app.pending.is_none(), "inbox x never answers a form");
                    app.selected = Some("agent-a".into());
                    app.key(KeyEvent {
                        kind: KeyEventKind::Release,
                        ..key('y')
                    });
                    assert!(app.kill_armed() && app.pending.is_none());
                    app.key(KeyEvent { kind, ..key('y') });
                }
                match ch {
                    's' | 'x' => {
                        let mode = if ch == 's' {
                            StopMode::Park
                        } else {
                            StopMode::Kill
                        };
                        assert!(matches!(app.pending, Some(Work::Stop {
                            ref id, mode: actual, before: Some(Lifecycle::Parked { auto: None }),
                        }) if id == &AgentId::from("agent-b") && actual == mode));
                        assert_eq!(
                            app.status,
                            if ch == 's' {
                                "Parking agent-b…"
                            } else {
                                "Killing agent-b…"
                            }
                        );
                    }
                    'R' => {
                        assert!(matches!(app.pending, Some(Work::Resume(ref ids))
                            if ids == &[AgentId::from("agent-b")]));
                        assert_eq!(app.status, "Resuming agent-b…");
                    }
                    'a' => assert!(app.pending.is_none()),
                    _ => unreachable!(),
                }
            }
        }
    }
}

#[test]
fn leader_missing_selection_and_pending_actions_keep_their_errors() {
    for ch in ['a', 's', 'x', 'R'] {
        let mut app = app();
        app.selected = None;
        app.key(key(' '));
        assert_eq!(app.key(key(ch)), None);
        assert_eq!(app.status, "No agent selected");
        assert!(app.pending.is_none() && !app.kill_armed());
    }
    for event in [key('s'), key('R'), key('x'), ctrl('r')] {
        let mut app = app();
        app.agents[1].lifecycle = Lifecycle::Interrupted { reason: None };
        app.pending = Some(Work::Interrupt("agent-b".into()));
        app.mutation_pending = true;
        app.key(key(' '));
        app.key(event);
        if event == key('x') {
            assert!(
                app.kill_armed(),
                "confirmation still precedes pending refusal"
            );
            app.key(key('y'));
        }
        assert_eq!(app.status, "Another action is in progress; try again");
        assert!(
            matches!(app.pending, Some(Work::Interrupt(ref id)) if id == &AgentId::from("agent-b"))
        );
    }
    for event in [
        key('Y'),
        ctrl('y'),
        KeyEvent::new(CrosstermKeyCode::Char('y'), KeyModifiers::SHIFT),
        code(CrosstermKeyCode::Esc),
    ] {
        let mut app = app();
        app.key(key(' '));
        app.key(key('x'));
        app.key(event);
        assert_eq!(app.status, "Kill agent-a cancelled");
        assert!(app.pending.is_none() && !app.kill_armed());
    }
}

#[test]
fn leader_inbox_help_and_resume_all_do_not_require_a_selection() {
    for event in [key('r'), key('?'), ctrl('r')] {
        let mut app = app();
        app.selected = None;
        app.agents[1].lifecycle = Lifecycle::Interrupted { reason: None };
        app.key(key(' '));
        assert_eq!(app.key(event), None);
        assert!(app.leader_deadline.is_none());
        if event == key('r') {
            assert_eq!(app.focus, Focus::Inbox);
            assert!(app.pending.is_none());
        } else if event == key('?') {
            assert!(app.popup.help && app.pending.is_none());
        } else {
            assert!(matches!(app.pending, Some(Work::Resume(ref ids))
                if ids == &[AgentId::from("agent-b")]));
            assert_eq!(app.status, "Resuming 1 interrupted agent(s)…");
        }
    }
}

#[test]
fn global_interrupt_and_help_keep_precedence_over_a_pending_leader() {
    let mut app = app();
    app.inbox.requests = vec![text_request("B", "agent-b")];
    app.open_inbox();
    app.key(key(' '));
    let deadline = app.leader_deadline;
    app.key(ctrl('c'));
    assert!(
        matches!(app.pending, Some(Work::Interrupt(ref id)) if id == &AgentId::from("agent-b"))
    );
    assert_eq!(app.leader_deadline, deadline);
    app.popup.help = true;
    app.key(key('x'));
    assert!(!app.kill_armed());
    assert!(app.popup.help);
    assert_eq!(app.leader_deadline, deadline);
    app.key(code(CrosstermKeyCode::Esc));
    assert!(!app.popup.help && app.leader_deadline.is_none());
}

#[test]
fn leader_popup_preserves_literal_rows_styles_and_geometry() {
    for (width, height, left, top) in [(160, 40, 49, 32), (80, 24, 9, 16), (40, 20, 0, 12)] {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| draw_leader(frame, frame.area()))
            .unwrap();
        let buffer = terminal.backend().buffer();
        assert_eq!(buffer[(left, top)].symbol(), "┌");
        let popup_width = if width == 40 { 40 } else { 62 };
        assert_eq!(buffer[(left + popup_width - 1, top + 6)].symbol(), "┘");
        for (row, expected) in [
            " a attach    r inbox",
            " s park      x kill",
            " R resume   ctrl+r resume all",
            " ? help",
        ]
        .into_iter()
        .enumerate()
        {
            let actual: String = (left + 1..left + popup_width - 1)
                .map(|x| buffer[(x, top + 1 + row as u16)].symbol())
                .collect();
            assert_eq!(actual.trim_end(), expected);
            let cell = &buffer[(left + 2, top + 1 + row as u16)];
            assert_eq!(cell.fg, Color::Cyan);
            assert!(cell.modifier.contains(Modifier::DIM));
        }
        for (column, row) in [(14, 1), (14, 2), (13, 3)] {
            assert_eq!(buffer[(left + column, top + row)].fg, Color::Cyan);
        }
        let label = &buffer[(left + 4, top + 1)];
        assert_eq!(label.fg, Color::Reset);
        assert!(label.modifier.contains(Modifier::DIM));
    }
    let mut terminal = Terminal::new(TestBackend::new(2, 2)).unwrap();
    terminal
        .draw(|frame| draw_leader(frame, frame.area()))
        .unwrap();
    assert!(
        terminal
            .backend()
            .buffer()
            .content
            .iter()
            .all(|cell| cell.symbol() == " ")
    );
}

#[test]
fn leader_expires_and_the_next_key_is_routed_normally() {
    let mut app = app();
    let status = app.status.clone();
    let started = Instant::now();
    app.key(key(' '));
    let deadline = app.leader_deadline.expect("leader starts a timer");
    assert!(deadline.duration_since(started) >= Duration::from_secs(15));
    assert!(app.expire_leader(deadline));
    assert!(app.leader_deadline.is_none());
    assert_eq!(app.status, status, "expiry preserves unrelated status");
    assert!(!screen(&mut app, 80, 24).contains("Leader"));

    app.key(key('i'));
    assert_eq!(app.focus, Focus::Input);
}

#[test]
fn valid_and_invalid_leader_keys_close_the_overlay_immediately() {
    {
        let mut app = app();
        app.key(key(' '));
        assert!(screen(&mut app, 80, 24).contains("Leader"));
        app.key(key('r'));
        assert!(app.leader_deadline.is_none());
        assert!(!screen(&mut app, 80, 24).contains("Leader"));
        assert_eq!(app.focus, Focus::Inbox);
    }

    let mut invalid_app = app();
    invalid_app.key(key(' '));
    assert!(screen(&mut invalid_app, 80, 24).contains("Leader"));
    invalid_app.key(key('z'));
    assert!(invalid_app.leader_deadline.is_none());
    assert!(!screen(&mut invalid_app, 80, 24).contains("Leader"));
    assert_eq!(invalid_app.status, "Unknown leader key");
}

#[test]
fn escape_cancels_leader_and_still_reaches_the_focused_pane() {
    let mut app = app();
    let status = app.status.clone();
    app.focus = Focus::Transcript;
    app.hit_rects.narrow = true;
    app.key(key(' '));
    assert!(app.leader_deadline.is_some());

    assert!(screen(&mut app, 80, 24).contains("Leader"));
    app.key(code(CrosstermKeyCode::Esc));

    assert!(app.leader_deadline.is_none());
    assert!(!screen(&mut app, 80, 24).contains("Leader"));
    assert_eq!(
        app.status, status,
        "cancellation preserves unrelated status"
    );
    assert_eq!(
        app.focus,
        Focus::Tree,
        "Escape still reaches transcript handler"
    );
}

#[test]
fn leader_sequence_succeeds_before_its_deadline() {
    let mut app = app();
    app.key(key(' '));
    assert!(app.leader_deadline.is_some());

    let popup = screen(&mut app, 80, 24);
    for pair in ["attach", "inbox", "park", "kill", "resume all"] {
        assert!(popup.contains(pair), "missing {pair}: {popup}");
    }
    assert!(!popup.lines().last().unwrap().contains("Leader"), "{popup}");

    assert_eq!(
        app.key(key('a')),
        Some(HostAction::Attach("agent-a".into()))
    );
    assert!(app.leader_deadline.is_none());
    assert!(!screen(&mut app, 80, 24).contains("Leader"));
}

#[test]
fn selected_option_40_and_selected_request_remain_visible_with_long_prompt_scroll() {
    let mut app = app();
    app.inbox.requests = (0..45).map(|i| request(&i.to_string(), "agent-a", json!({
        "type":"string", "enum": (0..45).map(|n| format!("option-{n:02}")).collect::<Vec<_>>()
    }))).collect();
    // Keep a prompt much taller than the viewport, independently of choices.
    if let RequestBody::Elicitation(ref mut elicitation) = app.inbox.requests[0].body {
        let mut wire = serde_json::to_value(&*elicitation).unwrap();
        wire["message"] = json!(
            (0..100)
                .map(|n| format!("prompt-{n:02}\n"))
                .collect::<String>()
        );
        *elicitation = serde_json::from_value(wire).unwrap();
    }
    app.open_inbox();
    for _ in 0..40 {
        app.key(key('j'));
    }
    let text = screen(&mut app, 110, 28);
    assert!(text.contains("› 41. option-40"), "{text}");
    assert!(text.contains("prompt-00"));
    app.key(code(CrosstermKeyCode::PageDown));
    let text = screen(&mut app, 110, 28);
    assert!(text.contains("prompt-03"), "{text}");
    assert!(text.contains("› 41. option-40"));
    app.key(code(CrosstermKeyCode::Enter));
    let Some(Work::Respond { response, .. }) = app.pending.take() else {
        panic!()
    };
    assert_eq!(
        serde_json::to_value(response).unwrap()["response"]["content"]["answer"],
        "option-40"
    );
    app.mutation_pending = false;
    for _ in 0..40 {
        app.key(key(']'));
    }
    let text = screen(&mut app, 110, 28);
    assert!(text.contains("question-40"), "{text}");
    assert!(app.inbox.inbox_scroll > 0);
}

#[test]
fn visible_tree_rows_preserve_natural_order_levels_and_invalid_fallbacks() {
    let mut app = App {
        agents: vec![
            tree_agent("root", "director", None),
            tree_agent("ten", "worker-10", Some("root")),
            tree_agent("two", "worker-2", Some("root")),
            tree_agent("two-later", "worker-2", Some("root")),
            tree_agent("nested", "nested", Some("two")),
            tree_agent("stray-child", "stray-child", Some("orphan")),
            tree_agent("orphan", "orphan", Some("missing")),
            tree_agent("cycle-a", "cycle-a", Some("cycle-b")),
            tree_agent("cycle-b", "cycle-b", Some("cycle-a")),
            tree_agent("cycle-child", "cycle-child", Some("cycle-a")),
        ],
        ..App::default()
    };

    let rows: Vec<_> = app
        .visible_agents()
        .iter()
        .map(|(row, level, has_children)| {
            (row.id.0.as_str(), row.name.as_str(), *level, *has_children)
        })
        .collect();
    assert_eq!(
        rows,
        [
            ("root", "director", 0, true),
            ("two", "worker-2", 1, true),
            ("nested", "nested", 2, false),
            ("two-later", "worker-2", 1, false),
            ("ten", "worker-10", 1, false),
            ("stray-child", "stray-child", 1, false),
            ("orphan", "orphan", 0, true),
            ("cycle-a", "cycle-a", 10, true),
            ("cycle-b", "cycle-b", 10, true),
            ("cycle-child", "cycle-child", 10, false),
        ]
    );

    app.collapsed.insert("root".into());
    let names: Vec<_> = app
        .visible_agents()
        .iter()
        .map(|(row, _, _)| row.id.0.as_str())
        .collect();
    assert_eq!(
        names,
        [
            "root",
            "stray-child",
            "orphan",
            "cycle-a",
            "cycle-b",
            "cycle-child"
        ]
    );

    app.collapsed.clear();
    app.collapsed.insert("orphan".into());
    let names: Vec<_> = app
        .visible_agents()
        .iter()
        .map(|(row, _, _)| row.id.0.as_str())
        .collect();
    assert!(!names.contains(&"stray-child"));
    assert!(names.contains(&"orphan"));

    app.collapsed.clear();
    app.collapsed.insert("cycle-a".into());
    let names: Vec<_> = app
        .visible_agents()
        .iter()
        .map(|(row, _, _)| row.id.0.as_str())
        .collect();
    assert!(!names.contains(&"cycle-a"));
    assert!(!names.contains(&"cycle-b"));
    assert!(!names.contains(&"cycle-child"));
}

#[test]
fn duplicate_ids_do_not_hide_an_unrelated_fallback_row() {
    let app = App {
        agents: vec![
            tree_agent("collapsed", "collapsed", None),
            tree_agent("duplicate", "collapsed-child", Some("collapsed")),
            tree_agent("duplicate", "unrelated-fallback", Some("missing")),
        ],
        collapsed: [AgentId::from("collapsed")].into(),
        ..App::default()
    };

    let names: Vec<_> = app
        .visible_agents()
        .iter()
        .map(|(row, _, _)| row.name.as_str())
        .collect();
    assert_eq!(names, ["collapsed", "unrelated-fallback"]);
}

#[test]
fn duplicate_id_fallback_uses_first_parent_and_stops_at_repeated_ids() {
    let app = App {
        agents: vec![
            tree_agent("root", "root", None),
            tree_agent("dup", "first-dup", Some("dup")),
            tree_agent("dup", "root-child-dup", Some("root")),
            tree_agent("dup", "orphan-dup", Some("missing")),
        ],
        collapsed: [AgentId::from("root")].into(),
        ..App::default()
    };

    let names: Vec<_> = app
        .visible_agents()
        .iter()
        .map(|(row, _, _)| row.name.as_str())
        .collect();
    assert_eq!(names, ["root", "first-dup"]);
}

#[test]
fn tree_click_selects_the_row_at_its_rendered_fallback_position() {
    let mut app = App {
        agents: vec![
            tree_agent("child", "child", Some("orphan")),
            tree_agent("root", "root", None),
            tree_agent("orphan", "orphan", Some("missing")),
        ],
        selected: Some("root".into()),
        focus: Focus::Tree,
        ..App::default()
    };
    let rendered = screen(&mut app, 120, 14);
    let (y, x) = tree_column(&rendered, "child");
    app.mouse(
        MouseEventKind::Down(crossterm::event::MouseButton::Left),
        x as u16,
        y as u16,
    );
    assert_eq!(app.selected, Some("child".into()));

    let rendered = screen(&mut app, 120, 14);
    let (y, x) = tree_column(&rendered, "child");
    let mut terminal = Terminal::new(TestBackend::new(120, 14)).unwrap();
    terminal.draw(|frame| app.draw(frame)).unwrap();
    assert!(
        terminal.backend().buffer()[(x as u16, y as u16)]
            .modifier
            .contains(Modifier::REVERSED)
    );
}

#[test]
fn tree_page_moves_selection_and_narrow_tree_remains_the_agent_browser() {
    let mut app = app();
    app.agents = (0..40).map(|n| row(&format!("agent-{n:02}"))).collect();
    app.selected = Some("agent-00".into());
    app.key(code(CrosstermKeyCode::PageDown));
    assert_eq!(app.selected, Some("agent-10".into()));
    let text = screen(&mut app, 110, 10);
    assert!(text.contains("agent-10"));
    assert!(app.tree_scroll > 0);
    app.key(code(CrosstermKeyCode::PageUp));
    assert_eq!(app.selected, Some("agent-00".into()));
    app.focus = Focus::Tree;
    let text = screen(&mut app, 60, 16);
    assert!(
        text.lines().next().unwrap().contains("Agents"),
        "tree remains inventory: {text}"
    );
    assert!(
        !text.contains("inbox:0"),
        "header mail glyph has no count: {text}"
    );
    app.key(key('j'));
    assert_eq!(app.selected, Some("agent-01".into()));
    let text = screen(&mut app, 60, 16);
    assert!(text.contains("agent-01"), "tree selection: {text}");
}

fn nested_app() -> App {
    let mut director = row("director");
    director.role = Role::Director;
    let mut worker = row("worker-1");
    worker.parent_id = Some("director".into());
    worker.depth = 1;
    worker.open_requests = 2;
    let mut sub = row("sub-1");
    sub.parent_id = Some("worker-1".into());
    sub.depth = 2;
    App {
        agents: vec![director, worker, sub, row("solo")],
        selected: Some("director".into()),
        editor_agent: Some("director".into()),
        link_state: LinkState {
            connected: true,
            ..LinkState::default()
        },
        ..App::default()
    }
}

/// The column where `name` starts on the first tree row (a `│` row) naming it.
fn tree_column(rendered: &str, name: &str) -> (usize, usize) {
    rendered
        .lines()
        .enumerate()
        .filter(|(_, l)| l.starts_with('│'))
        .find_map(|(y, l)| l.find(name).map(|byte| (y, l[..byte].chars().count())))
        .unwrap_or_else(|| panic!("{name}: {rendered}"))
}

#[test]
fn transcript_is_borderless_with_one_cell_gutters_and_full_height_in_both_layouts() {
    for (width, height) in [(120, 30), (60, 30)] {
        let narrow = width < 92;
        let mut app = app();
        app.focus = Focus::Transcript;
        app.link_state.connected = false;
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| app.draw(frame)).unwrap();

        let pane_x = if narrow { 0 } else { (width / 3).clamp(25, 42) };
        let pane_width = if narrow { width } else { width - pane_x };
        let pane_y = 0;
        let pane_height = height - 1;
        let transcript_y = pane_y + 2;
        let transcript_height = pane_height - 5; // header, input content and its two borders
        assert_eq!(
            app.hit_rects.transcript_inner,
            Rect::new(pane_x + 1, transcript_y, pane_width - 2, transcript_height,),
            "one-column side insets, with no top/bottom border rows ({width}x{height})"
        );
        assert_eq!(
            app.hit_rects.input_rect.y,
            app.hit_rects.transcript_inner.y + app.hit_rects.transcript_inner.height,
            "no empty row between transcript and input"
        );
        assert_eq!(
            app.hit_rects.input_rect.height, 3,
            "the input frame remains"
        );

        let buffer = terminal.backend().buffer();
        for y in app.hit_rects.transcript_inner.y..app.hit_rects.input_rect.y {
            assert_eq!(buffer[(pane_x, y)].symbol(), " ", "left frame at row {y}");
            assert_eq!(
                buffer[(pane_x + pane_width - 1, y)].symbol(),
                " ",
                "right frame at row {y}"
            );
        }
        let footer = (0..width)
            .map(|x| buffer[(x, height - 1)].symbol())
            .collect::<String>();
        assert!(!footer.contains("TRANSCRIPT"), "focus label: {footer}");
    }
}

#[test]
fn narrow_tab_cycles_tree_transcript_inbox_and_input_panes() {
    for (width, height) in [(60, 30), (40, 20)] {
        let mut app = nested_app();
        // Tab visits the inbox only while it has requests.
        app.inbox.requests = vec![request("A", "worker-1", json!({"type":"boolean"}))];
        app.focus = Focus::Tree;
        let tree = screen(&mut app, width, height);
        assert!(tree.lines().next().unwrap().contains("Agents"), "{tree}");
        assert!(tree.contains("Agents"), "{width}x{height}: {tree}");
        assert!(!tree.contains("TRANSCRIPT"), "{width}x{height}: {tree}");
        let (_, director) = tree_column(&tree, "director");
        let (_, worker) = tree_column(&tree, "worker-1");
        let (_, sub) = tree_column(&tree, "sub-1");
        let (_, solo) = tree_column(&tree, "solo");
        assert!(worker > director && sub > worker, "{tree}");
        assert_eq!(solo, director, "top-level rows line up: {tree}");
        assert!(tree.contains("?2"), "{tree}");
        assert!(
            app.hit_rects.input_rect.height >= 3,
            "the input stays below the tree"
        );
        assert!(
            app.hit_rects.tree_rect.height > 3,
            "{:?}",
            app.hit_rects.tree_rect
        );

        app.key(code(CrosstermKeyCode::Tab));
        assert_eq!(app.focus, Focus::Transcript);
        let transcript = screen(&mut app, width, height);
        assert!(
            !transcript.contains("TRANSCRIPT"),
            "footer omits active-pane names: {transcript}"
        );
        assert!(!transcript.contains("Agents"), "{transcript}");
        assert_eq!(
            app.hit_rects.tree_rect,
            Rect::default(),
            "no hidden tree takes clicks"
        );

        app.key(code(CrosstermKeyCode::Tab));
        assert_eq!(app.focus, Focus::Inbox);
        let inbox = screen(&mut app, width, height);
        assert!(inbox.contains("Inbox"), "{inbox}");
        assert!(!inbox.contains("Transcript"), "{inbox}");
        assert_eq!(
            app.hit_rects.tree_rect,
            Rect::default(),
            "no hidden tree takes clicks"
        );

        app.key(code(CrosstermKeyCode::Tab));
        assert_eq!(app.focus, Focus::Input);
        let input = screen(&mut app, width, height);
        assert!(
            !input.lines().last().unwrap().contains("INPUT"),
            "footer: {input}"
        );
        assert!(
            app.hit_rects.transcript_inner.height > 0,
            "the transcript stays visible"
        );
        // Insert mode keeps Tab for the editor; Esc enters Normal mode,
        // where Tab cycles back to the tree.
        app.key(code(CrosstermKeyCode::Esc));
        app.key(code(CrosstermKeyCode::Tab));
        assert_eq!(app.focus, Focus::Tree);
        assert!(screen(&mut app, width, height).contains("Agents"));
    }
}

#[test]
fn transcript_mouse_and_keyboard_navigation_use_the_borderless_viewport() {
    use demi_render::model::{Item, ItemBody, Tool, ToolKind, ToolStatus};

    for (width, height) in [(120, 16), (60, 16)] {
        let mut app = app();
        app.focus = Focus::Transcript;
        app.transcript_state.transcript = TranscriptView::new(
            (0..40)
                .map(|id| Item {
                    id,
                    rev: 0,
                    body: ItemBody::Tool(Tool {
                        name: "bash".into(),
                        kind: ToolKind::Execute,
                        params: format!("command-{id}"),
                        status: ToolStatus::Done,
                        output: vec![],
                        summary: Some(format!("done-{id}")),
                    }),
                })
                .collect(),
        );
        screen(&mut app, width, height);
        let bottom = app.transcript_state.previous_transcript_max;
        assert!(bottom > 3, "fixture should scroll at {width}x{height}");
        let top = app.hit_rects.transcript_inner.y;
        let gutter_x = app.hit_rects.transcript_inner.x - 1;
        let content_x = app.hit_rects.transcript_inner.x;
        app.mouse(MouseEventKind::ScrollUp, gutter_x, top);
        assert_eq!(
            app.transcript_state.transcript.scroll, bottom,
            "gutter is not the viewport"
        );
        app.mouse(MouseEventKind::ScrollUp, content_x, top);
        assert_eq!(
            app.transcript_state.transcript.scroll,
            bottom - 3,
            "content wheel scrolls"
        );

        let first_visible = app.transcript_state.transcript.scroll as u64;
        app.mouse(
            MouseEventKind::Down(crossterm::event::MouseButton::Left),
            content_x,
            top,
        );
        assert_eq!(app.focus, Focus::Transcript);
        assert_eq!(
            app.transcript_state.transcript.focused, None,
            "a press must not reflow a possible drag"
        );
        app.mouse(
            MouseEventKind::Up(crossterm::event::MouseButton::Left),
            content_x,
            top,
        );
        assert_eq!(app.transcript_state.transcript.focused, Some(first_visible));
        assert!(
            app.transcript_state
                .transcript
                .expanded
                .contains(&first_visible)
        );
        app.key(key('.'));
        assert_eq!(
            app.transcript_state.transcript.focused,
            Some(first_visible + 1)
        );
        app.key(code(CrosstermKeyCode::Enter));
        assert!(
            app.transcript_state
                .transcript
                .expanded
                .contains(&(first_visible + 1))
        );
    }
}

#[test]
fn transcript_draw_reflows_before_clamping_and_keeps_tail_or_scrollback() {
    use demi_render::model::{Item, ItemBody};

    let mut app = app();
    app.focus = Focus::Transcript;
    app.transcript_state.transcript = TranscriptView::new(
        (0..8)
            .map(|id| Item {
                id,
                rev: 0,
                body: ItemBody::Assistant(format!("{}TAIL-{id}", "word ".repeat(50))),
            })
            .collect(),
    );
    assert!(screen(&mut app, 120, 16).contains("TAIL-7"));
    let wide_max = app.transcript_state.previous_transcript_max;
    assert!(wide_max > 1);
    assert_eq!(app.transcript_state.transcript.scroll, wide_max);

    assert!(screen(&mut app, 40, 16).contains("TAIL-7"));
    assert!(
        app.transcript_state.previous_transcript_max > wide_max,
        "narrow text reflows"
    );
    assert_eq!(
        app.transcript_state.transcript.scroll,
        app.transcript_state.previous_transcript_max
    );

    app.transcript_state.transcript.scroll = 1;
    assert!(!screen(&mut app, 120, 16).contains("TAIL-7"));
    assert_eq!(
        app.transcript_state.transcript.scroll, 1,
        "scrollback does not follow the tail"
    );
    assert!(screen(&mut app, 120, 100).contains("TAIL-7"));
    assert_eq!(app.transcript_state.previous_transcript_max, 0);
    assert_eq!(
        app.transcript_state.transcript.scroll, 0,
        "scrollback clamps to the new bounds"
    );
}

#[test]
fn inbox_layout_shows_full_pane_navigation_only_on_narrow_terminals() {
    for (width, height) in [(50, 30), (120, 30)] {
        let mut app = app();
        app.inbox.requests = vec![text_request("A", "agent-a"), text_request("B", "agent-b")];
        app.open_inbox();
        let rendered = screen(&mut app, width, height);
        assert!(rendered.contains("Inbox"), "{width}x{height}: {rendered}");
        assert!(
            rendered.contains("question-A"),
            "{width}x{height}: {rendered}"
        );
        assert!(
            app.hit_rects.input_rect.height >= 3,
            "{width}: {:?}",
            app.hit_rects.input_rect
        );

        assert!(rendered.contains("question-B"), "{rendered}");
        if width < 92 {
            assert!(!rendered.contains("default-A"), "list only: {rendered}");
            assert!(
                app.hit_rects.inbox_list_rect.height > 10,
                "list should use the pane: {rendered}"
            );
            app.key(code(CrosstermKeyCode::Enter));
            let detail = screen(&mut app, width, height);
            assert!(detail.contains("question-A"), "{detail}");
            assert!(!detail.contains("question-B"), "detail only: {detail}");
            assert_eq!(app.hit_rects.inbox_list_rect, Rect::default());
            let answer_row = detail
                .lines()
                .position(|line| line.contains("default-A"))
                .expect("answer editor is visible");
            let editor_bottom = detail
                .lines()
                .position(|line| line.contains("INSERT"))
                .expect("answer editor footer is visible");
            assert!(
                editor_bottom - answer_row >= 10,
                "full-pane detail: {detail}"
            );
        } else {
            let prompt_row = rendered
                .lines()
                .find(|line| line.contains("question-A"))
                .unwrap();
            assert_eq!(
                prompt_row.matches("question-A").count(),
                2,
                "wide list and detail start side by side: {rendered}"
            );
            assert!(rendered.contains("default-A"), "{rendered}");
        }
    }
}

#[test]
fn narrow_inbox_list_opens_readable_full_pane_detail_and_esc_returns_in_steps() {
    let mut app = app();
    let mut select = request(
        "long",
        "agent-b",
        json!({
            "type":"string",
            "enum":[
                "Alpha — first option has a long explanatory description that stays readable in detail",
                "Beta — second option has another long description for navigation coverage"
            ]
        }),
    );
    if let RequestBody::Elicitation(ref mut elicitation) = select.body {
        let mut wire = serde_json::to_value(&*elicitation).unwrap();
        wire["message"] = json!(
            "A deliberately long question that wraps across the available narrow inbox pane and remains readable without nested boxes or constrained columns."
        );
        *elicitation = serde_json::from_value(wire).unwrap();
    }
    app.inbox.requests = vec![text_request("other", "agent-b"), select];
    app.open_inbox();
    let list = screen(&mut app, 46, 22);
    assert!(list.contains("question-other"), "{list}");
    app.key(key('j'));
    assert_eq!(app.inbox.inbox_index, 1);
    app.key(code(CrosstermKeyCode::Enter));
    let detail = screen(&mut app, 46, 22);
    assert!(detail.contains("deliberately long question"), "{detail}");
    assert!(
        detail.contains("From agent-b"),
        "request owner is identified: {detail}"
    );
    assert!(detail.contains("1. Alpha"), "{detail}");
    assert!(detail.contains("Alpha — first option"), "{detail}");
    assert!(
        detail.contains("description that stays readable"),
        "{detail}"
    );
    assert!(
        !detail.contains(" Requests "),
        "no nested list box: {detail}"
    );
    app.key(code(CrosstermKeyCode::Esc));
    assert!(!app.inbox.inbox_detail_open);
    assert_eq!(app.focus, Focus::Inbox);
    app.key(code(CrosstermKeyCode::Esc));
    assert_eq!(app.focus, app.prior_focus);
}

#[test]
fn narrow_permission_details_keep_long_option_names_visible() {
    let mut app = app();
    app.inbox.requests = vec![serde_json::from_value(json!({
        "id":"permission", "agentId":"agent-b", "createdAt":1, "nativeId":"native",
        "body":{"kind":"permission","request":{
            "sessionId":"s", "toolCall":{"toolCallId":"tool","title":"bash"},
            "options":[{"optionId":"allow","name":"Allow this operation after reviewing its long explanation","kind":"allow_once"}]
        }}
    })).unwrap()];
    app.open_inbox();
    screen(&mut app, 44, 20);
    app.key(code(CrosstermKeyCode::Enter));
    let detail = screen(&mut app, 44, 20);
    assert!(detail.contains("From agent-b"), "{detail}");
    assert!(detail.contains("Allow this operation"), "{detail}");
    assert!(detail.contains("long explanation"), "{detail}");
    assert!(detail.contains("allow once"), "{detail}");
}

#[test]
fn narrow_text_answer_requires_open_detail_before_editing_or_leaving_editor_mode() {
    let mut app = app();
    app.inbox.requests = vec![text_request("text", "agent-a")];
    app.open_inbox();
    screen(&mut app, 60, 18);
    let draft = app.inbox.inbox_editor.text().to_owned();
    app.paste("PRIVATE CLIPBOARD");
    assert_eq!(
        app.inbox.inbox_editor.text(),
        draft,
        "list view has no hidden editing"
    );
    let revision = app.inbox.inbox_revision;
    app.inbox.prompt_scroll = 6;
    for event in [
        ctrl('x'),
        ctrl('g'),
        key('x'),
        key('['),
        key(']'),
        key(' '),
        key('i'),
        code(CrosstermKeyCode::PageDown),
        code(CrosstermKeyCode::PageUp),
        code(CrosstermKeyCode::Left),
        code(CrosstermKeyCode::Right),
    ] {
        app.key(event);
        assert_eq!(app.inbox.inbox_editor.text(), draft, "{event:?}");
        assert_eq!(app.inbox.inbox_revision, revision, "{event:?}");
        assert_eq!(app.inbox.prompt_scroll, 6, "{event:?}");
        assert_eq!(app.focus, Focus::Inbox, "{event:?}");
        assert!(app.inbox.inbox_editor.is_inserting(), "{event:?}");
        assert!(!app.inbox.inbox_detail_open, "{event:?}");
        assert!(app.pending.is_none(), "{event:?}");
        assert!(app.leader_deadline.is_none(), "{event:?}");
        assert!(!app.redraw_after_external, "{event:?}");
    }
    app.key(code(CrosstermKeyCode::Enter));
    app.key(code(CrosstermKeyCode::PageDown));
    assert_eq!(
        app.inbox.prompt_scroll, 9,
        "detail alone scrolls the prompt"
    );
    app.key(code(CrosstermKeyCode::PageUp));
    assert_eq!(app.inbox.prompt_scroll, 6);
    app.paste("answer");
    assert_eq!(app.inbox.inbox_editor.text(), format!("{draft}answer"));
    app.key(code(CrosstermKeyCode::Esc));
    assert!(
        app.inbox.inbox_detail_open,
        "first Esc retains Helix Insert→Normal"
    );
    assert_eq!(app.inbox.inbox_editor.mode(), demi_editor::Mode::Normal);
    app.key(code(CrosstermKeyCode::Esc));
    assert!(
        !app.inbox.inbox_detail_open,
        "second Esc returns to the list"
    );
}

#[test]
fn the_agent_header_leads_and_the_footer_leads_with_the_throbber_and_mail() {
    let mut app = app();
    app.focus = Focus::Transcript;
    for width in [60, 120] {
        let mut terminal = Terminal::new(TestBackend::new(width, 18)).unwrap();
        terminal.draw(|frame| app.draw(frame)).unwrap();
        let buffer = terminal.backend().buffer();
        let row = |y: u16| -> String { (0..width).map(|x| buffer[(x, y)].symbol()).collect() };
        // No app name or identity row: the agent header is the first row,
        // its name drawn as a tab.
        assert!(row(0).contains("agent-a Pi · default model"), "{}", row(0));
        let x = (0..width)
            .find(|&x| {
                row(0)[..]
                    .chars()
                    .skip(x as usize)
                    .collect::<String>()
                    .starts_with("agent-a Pi")
            })
            .unwrap();
        assert!(!row(0).contains("demi ·"), "{}", row(0));
        let name = &buffer[(x, 0)];
        assert_eq!(name.symbol(), "a");
        assert_eq!(name.fg, Color::Cyan);
        assert!(name.modifier.contains(Modifier::BOLD | Modifier::REVERSED));
        assert!(!buffer[(x + 7, 0)].modifier.contains(Modifier::REVERSED));
        assert!(row(17).starts_with("✉"), "{}", row(17));
    }
    app.inbox.requests = vec![text_request("waiting", "agent-a")];
    app.agents[0].name = "implementation-worker-with-a-very-long-name".into();
    let long_name = screen(&mut app, 40, 18);
    let footer = long_name.lines().last().unwrap();
    assert!(footer.starts_with("✉"), "{long_name}");
    assert!(!footer.contains("inbox:1"), "{long_name}");
}

#[test]
fn mail_glyph_pulses_independently_while_idle_and_stops_for_stale_snapshots() {
    let mut app = app();
    screen(&mut app, 60, 18);
    assert_eq!(
        app.mail_style(),
        theme::MUTED,
        "empty inbox uses muted gray"
    );
    assert!(!app.spinner_active());
    assert_eq!(app.spinner_glyph(), None);

    app.inbox.requests = vec![text_request("waiting", "agent-a")];
    app.agents
        .iter_mut()
        .for_each(|row| row.status = RunStatus::Idle);
    app.hit_rects.narrow = true;
    app.link_state.link = Link::Up;
    let start = Instant::now();
    assert!(
        !app.tick_mail_pulse(start),
        "initial tick only arms the timer"
    );
    assert_eq!(app.mail_style().fg, Some(Color::Yellow));
    assert!(
        !app.spinner_active(),
        "waiting requests do not spin the footer"
    );
    assert_eq!(app.spinner_glyph(), None);
    assert!(!app.tick_mail_pulse(start + MAIL_PULSE_INTERVAL - Duration::from_millis(1)));
    assert!(app.tick_mail_pulse(start + MAIL_PULSE_INTERVAL));
    assert_eq!(app.mail_style().fg, Some(Color::Magenta));
    assert!(!app.spinner_active());
    assert!(app.tick_mail_pulse(start + 2 * MAIL_PULSE_INTERVAL));
    assert_eq!(app.mail_style().fg, Some(Color::Yellow));

    // Start stale while visibly in the magenta phase: stale gating must both
    // stop the pulse and reset its frame/timer independently.
    app.mail_pulse_frame = true;
    app.mail_pulse_next_tick = Some(start + 3 * MAIL_PULSE_INTERVAL);
    app.link_state.snapshot_inflight = true;
    assert!(
        app.tick_mail_pulse(start + 3 * MAIL_PULSE_INTERVAL),
        "phase reset requests redraw"
    );
    assert!(!app.mail_pulse_frame, "stale snapshot resets the phase");
    assert_eq!(app.mail_pulse_next_tick, None, "stale timer is cleared");

    // A lagged feed drops the subscription and freezes mail animation until
    // the resubscription establishes a current snapshot.
    app.link_state.snapshot_inflight = false;
    app.mail_pulse_frame = true;
    app.link_state.link = Link::Up;
    let (tx, rx) = mpsc::channel();
    app.link_state.feed = Some(rx);
    tx.send(Feed::Note(Notification::Lagged)).unwrap();
    app.drain_feed();
    assert!(matches!(app.link_state.link, Link::Down(_)));
    assert!(
        app.tick_mail_pulse(start + 4 * MAIL_PULSE_INTERVAL),
        "lagged phase reset redraws"
    );
    assert!(!app.mail_pulse_frame);

    // The disconnected gate is independent of the stale-snapshot gate.
    app.link_state.link = Link::Up;
    app.mail_pulse_frame = true;
    app.mail_pulse_next_tick = Some(start + 5 * MAIL_PULSE_INTERVAL);
    app.link_state.connected = false;
    assert!(app.tick_mail_pulse(start + 5 * MAIL_PULSE_INTERVAL));
    assert!(
        !app.mail_pulse_frame,
        "disconnection freezes at the reset phase"
    );
    assert_eq!(app.mail_pulse_next_tick, None);
    assert!(
        !app.spinner_active(),
        "disconnection does not start work animation"
    );

    // Reconnect re-arms a fresh interval rather than immediately toggling.
    app.link_state.connected = true;
    assert!(!app.tick_mail_pulse(start + 6 * MAIL_PULSE_INTERVAL));
    assert!(app.tick_mail_pulse(start + 7 * MAIL_PULSE_INTERVAL));
    assert_eq!(app.mail_style().fg, Some(Color::Magenta));
}

#[test]
fn inbox_tabs_precede_list_detail_and_text_form_routing() {
    for (narrow, detail) in [(true, false), (true, true), (false, false)] {
        for requests in [
            vec![],
            vec![text_request("A", "agent-b")],
            vec![request("A", "agent-b", json!({"type":"boolean"}))],
        ] {
            for code in [CrosstermKeyCode::Tab, CrosstermKeyCode::BackTab] {
                let mut app = app();
                app.inbox.requests = requests.clone();
                app.open_inbox();
                app.hit_rects.narrow = narrow;
                app.inbox.inbox_detail_open = detail;
                let draft = app.inbox.inbox_editor.text();
                let revision = app.inbox.inbox_revision;
                app.key(KeyEvent::new(
                    code,
                    KeyModifiers::ALT | KeyModifiers::CONTROL,
                ));
                assert_eq!(app.inbox.inbox_editor.text(), draft);
                assert_eq!(app.inbox.inbox_revision, revision);
                assert_eq!(app.inbox.inbox_detail_open, detail);
                if code == CrosstermKeyCode::Tab {
                    assert_eq!(app.focus, Focus::Input);
                    assert!(app.pending.is_none());
                } else {
                    assert_eq!(app.focus, Focus::Inbox);
                    assert!(matches!(app.pending, Some(Work::Models {
                        ref id, kind: PickerKind::Thinking, cycle: true, revision: None,
                    }) if id == &AgentId::from("agent-a")));
                }
            }
        }
    }
}

#[test]
fn inbox_alt_arrows_share_request_navigation_and_reset_once_in_every_view() {
    for (narrow, detail) in [(true, false), (true, true), (false, false)] {
        for text in [false, true] {
            for modifiers in [
                KeyModifiers::ALT,
                KeyModifiers::ALT | KeyModifiers::CONTROL | KeyModifiers::SHIFT,
            ] {
                for (code, index) in [(CrosstermKeyCode::Left, 2), (CrosstermKeyCode::Right, 1)] {
                    let mut app = app();
                    app.inbox.requests = ["A", "B", "C"]
                        .map(|id| {
                            if text {
                                text_request(id, "agent-b")
                            } else {
                                request(id, "agent-b", json!({"type":"boolean"}))
                            }
                        })
                        .to_vec();
                    app.open_inbox();
                    app.hit_rects.narrow = narrow;
                    app.inbox.inbox_detail_open = detail;
                    app.inbox.inbox_editor.set_text("discard this draft");
                    app.inbox.choice_index = 1;
                    app.inbox.choice_scroll = 3;
                    app.inbox.prompt_scroll = 6;
                    app.inbox.inbox_free_scroll = true;
                    let revision = app.inbox.inbox_revision;
                    app.key(KeyEvent::new(code, modifiers));
                    assert_eq!(app.inbox.inbox_index, index);
                    assert_eq!(
                        app.inbox.inbox_request.as_ref(),
                        Some(&app.inbox.requests[index].id)
                    );
                    assert_eq!(app.inbox.inbox_revision, revision + 1);
                    assert_eq!(app.inbox.choice_index, 0);
                    assert_eq!(app.inbox.choice_scroll, 0);
                    assert_eq!(app.inbox.prompt_scroll, 0);
                    assert!(!app.inbox.inbox_free_scroll);
                    assert_eq!(app.inbox.inbox_detail_open, detail);
                    assert_eq!(app.focus, Focus::Inbox);
                    assert_eq!(
                        app.inbox.inbox_editor.text(),
                        if text {
                            format!("default-{}", ["A", "B", "C"][index])
                        } else {
                            String::new()
                        }
                    );
                    assert!(app.pending.is_none());
                }
            }
        }
    }
}

#[test]
fn inbox_empty_and_choice_views_keep_common_help_and_escape_routing() {
    for (narrow, detail) in [(true, false), (true, true), (false, false)] {
        for requests in [
            vec![],
            vec![request("A", "agent-b", json!({"type":"boolean"}))],
        ] {
            let mut app = app();
            app.inbox.requests = requests;
            app.focus = Focus::Transcript;
            app.open_inbox();
            app.hit_rects.narrow = narrow;
            app.inbox.inbox_detail_open = detail;
            let revision = app.inbox.inbox_revision;
            app.key(key('?'));
            assert!(app.popup.help);
            app.key(code(CrosstermKeyCode::Esc));
            assert!(!app.popup.help, "the first Esc only closes help");
            assert_eq!(app.inbox.inbox_detail_open, detail);
            assert_eq!(app.focus, Focus::Inbox);
            app.key(code(CrosstermKeyCode::Esc));
            if narrow && detail {
                assert!(!app.inbox.inbox_detail_open);
                assert_eq!(app.focus, Focus::Inbox);
                app.key(code(CrosstermKeyCode::Esc));
            }
            assert_eq!(app.focus, Focus::Transcript);
            assert_eq!(app.inbox.inbox_revision, revision);
            assert!(app.pending.is_none());
        }
    }
}

#[test]
fn inbox_is_a_focusable_pane_and_participates_in_tab_cycle() {
    let mut app = app();
    app.inbox.requests = vec![request("A", "agent-a", json!({"type":"boolean"}))];
    app.key(key('r'));
    assert_eq!(app.focus, Focus::Inbox, "r focuses the inbox pane");
    let rendered = screen(&mut app, 120, 30);
    assert!(rendered.contains("question-A"), "{rendered}");
    assert!(
        app.hit_rects.tree_rect.width > 0,
        "the agent tree remains visible"
    );
    assert!(
        app.hit_rects.input_rect.height >= 3,
        "the input remains visible"
    );

    app.key(code(CrosstermKeyCode::Tab));
    assert_eq!(app.focus, Focus::Input);
    app.key(code(CrosstermKeyCode::Esc));
    app.key(code(CrosstermKeyCode::Tab));
    assert_eq!(app.focus, Focus::Tree);
    app.key(code(CrosstermKeyCode::Tab));
    assert_eq!(app.focus, Focus::Transcript);
    app.key(code(CrosstermKeyCode::Tab));
    assert_eq!(app.focus, Focus::Inbox);
    app.key(code(CrosstermKeyCode::Esc));
    assert_eq!(
        app.focus,
        Focus::Transcript,
        "Esc returns to the pane Tab entered it from, not where `r` was last pressed"
    );
}

#[test]
fn tab_skips_an_empty_inbox() {
    let mut app = app();
    app.focus = Focus::Transcript;
    app.key(code(CrosstermKeyCode::Tab));
    assert_eq!(app.focus, Focus::Input, "no requests: transcript → input");
    app.inbox.requests = vec![request("A", "agent-a", json!({"type":"boolean"}))];
    app.focus = Focus::Transcript;
    app.key(code(CrosstermKeyCode::Tab));
    assert_eq!(app.focus, Focus::Inbox);
}

#[test]
fn answering_the_last_request_returns_to_the_prior_pane() {
    let mut app = app();
    app.inbox.requests = vec![
        request("A", "agent-a", json!({"type":"boolean"})),
        request("B", "agent-b", json!({"type":"boolean"})),
    ];
    app.focus = Focus::Transcript;
    app.key(key('r'));
    let revision = app.inbox.inbox_revision;
    app.complete(Completion::Responded {
        id: "A".into(),
        revision,
        result: Ok(()),
    });
    assert_eq!(app.focus, Focus::Inbox, "another request is still open");
    app.inbox.requests.retain(|r| r.id != "A".into());
    app.complete(Completion::Responded {
        id: "B".into(),
        revision,
        result: Ok(()),
    });
    assert_eq!(app.focus, Focus::Transcript);
}

#[test]
fn space_x_in_the_inbox_arms_the_kill_and_never_answers_the_form() {
    let mut app = app();
    app.inbox.requests = vec![request(
        "A",
        "agent-a",
        json!({"type":"string","enum":["red","blue"]}),
    )];
    app.key(key('r'));
    app.key(key(' '));
    assert!(app.leader_deadline.is_some(), "space starts the leader");
    app.key(key('x'));
    assert!(app.pending.is_none(), "x must not decline the request");
    assert!(app.kill_armed(), "space x arms the kill confirmation");
}

#[test]
fn i_puts_an_input_left_in_normal_mode_back_in_insert() {
    let mut app = app();
    app.key(key('i'));
    app.key(code(CrosstermKeyCode::Esc));
    assert_eq!(app.editor.mode(), demi_editor::Mode::Normal);
    app.focus = Focus::Tree;
    app.key(key('i'));
    assert_eq!(app.focus, Focus::Input);
    for c in "abc".chars() {
        app.key(key(c));
    }
    assert_eq!(
        app.editor.text(),
        "abc",
        "no character is taken as a command"
    );
}

#[test]
fn shared_palette_styles_are_passed_explicitly_to_the_editor_widget() {
    let styles = editor_styles(theme::OK);
    assert_eq!(styles.border, theme::OK);
    assert_eq!(styles.insert_mode, theme::MUTED);
    assert_eq!(styles.normal_mode, theme::EDITOR_NORMAL_MODE);
    assert_eq!(styles.select_mode, theme::EDITOR_SELECT_MODE);
    assert_eq!(styles.selection, theme::HIGHLIGHT);
    assert_eq!(styles.jump_label, theme::EDITOR_JUMP_LABEL);
    assert_eq!(styles.cursor, theme::EDITOR_CURSOR);

    let mut editor = Editor::new("palette");
    let mut terminal = Terminal::new(TestBackend::new(20, 4)).unwrap();
    terminal
        .draw(|frame| {
            let view = EditorView {
                editor: &editor,
                styles,
            };
            view.render(frame.area(), frame.buffer_mut());
        })
        .unwrap();
    let buffer = terminal.backend().buffer();
    assert_eq!(buffer[(0, 0)].fg, Color::Green);
    let insert_row = (0..20).map(|x| buffer[(x, 3)].symbol()).collect::<String>();
    let insert_at = insert_row[..insert_row.find("INSERT").unwrap()]
        .chars()
        .count() as u16;
    for x in insert_at..insert_at + 6 {
        assert!(buffer[(x, 3)].modifier.contains(Modifier::DIM));
    }

    assert_eq!(editor.handle_key(Key::new(KeyCode::Esc)), Outcome::Handled);
    terminal
        .draw(|frame| {
            let view = EditorView {
                editor: &editor,
                styles,
            };
            view.render(frame.area(), frame.buffer_mut());
        })
        .unwrap();
    let buffer = terminal.backend().buffer();
    let normal_row = (0..20).map(|x| buffer[(x, 3)].symbol()).collect::<String>();
    let normal_at = normal_row[..normal_row.find("NORMAL").unwrap()]
        .chars()
        .count() as u16;
    for x in normal_at..normal_at + 6 {
        assert_eq!(buffer[(x, 3)].fg, Color::Cyan);
        assert!(buffer[(x, 3)].modifier.contains(Modifier::BOLD));
    }
}

#[test]
fn footer_has_no_leading_separator_without_a_status() {
    let mut app = app();
    app.focus = Focus::Tree;
    app.set_status(String::new());
    let rendered = screen(&mut app, 100, 20);
    let footer = rendered.lines().last().unwrap().trim_start();
    assert!(footer.starts_with("✉ ? help · q quit"), "{footer:?}");
}

#[test]
fn wide_help_shows_every_entry_whole() {
    let mut app = app();
    app.popup.help = true;
    let rendered = screen(&mut app, 160, 40);
    assert!(
        rendered.contains("slash commands: ↑/↓ choose, tab complete"),
        "{rendered}"
    );
    assert!(
        rendered.contains("tab/enter insert, esc close"),
        "{rendered}"
    );
    let mut previous = 0;
    for action in [
        "Leader (space + key)",
        "space a  attach",
        "space r  inbox",
        "space s  park",
        "space x, then y  kill (confirm; parked: stop)",
        "space R  resume",
        "space ctrl+r  resume all",
        "space ?  this help",
    ] {
        let at = rendered
            .find(action)
            .unwrap_or_else(|| panic!("{action}: {rendered}"));
        assert!(at > previous, "leader entries stay in display order");
        previous = at;
    }
    assert!(rendered.contains("pgup/pgdn  move 10 agents"), "{rendered}");

    // Independent pre-refactor geometry: 39/51-column content, 93×26 modal.
    let mut terminal = Terminal::new(TestBackend::new(160, 40)).unwrap();
    terminal
        .draw(|frame| {
            assert_eq!(draw_help(frame, frame.area(), 99), 0);
        })
        .unwrap();
    let buffer = terminal.backend().buffer();
    assert_eq!(buffer[(33, 7)].symbol(), "┌");
    assert_eq!(buffer[(125, 32)].symbol(), "┘");
    assert_eq!(buffer[(74, 24)].symbol(), "L");
    assert!(buffer[(74, 24)].modifier.contains(Modifier::BOLD));
    assert_eq!(buffer[(76, 25)].fg, Color::Cyan);
}

#[test]
fn scrolling_narrow_help_shows_all_leader_descriptions_and_page_step() {
    let mut app = app();
    app.key(key(' '));
    app.key(key('?'));
    let mut seen = String::new();
    for _ in 0..80 {
        let rendered = screen(&mut app, 60, 20);
        assert!(rendered.contains("j/k scroll"), "single-column layout");
        seen.push_str(&rendered);
        seen.push('\n');
        app.key(key('j'));
    }
    for expected in [
        "pgup/pgdn move 10 agents",
        "Leader (space + key)",
        "space a attach",
        "space r inbox",
        "space s park",
        "space x, then y",
        "kill (confirm; parked: stop)",
        "space R resume",
        "space ctrl+r resume all",
        "space ? this help",
    ] {
        assert!(seen.contains(expected), "missing {expected}");
    }
    assert!(app.popup.help_scroll > 0);
    app.key(code(CrosstermKeyCode::Esc));
    assert!(!app.popup.help && app.popup.help_scroll == 0);
}

#[test]
fn inbox_list_click_selects_a_request_and_input_click_changes_pane() {
    let mut app = app();
    app.inbox.requests = vec![text_request("A", "agent-a"), text_request("B", "agent-b")];
    app.open_inbox();
    screen(&mut app, 60, 30);
    let list = app.hit_rects.inbox_list_rect;
    assert!(list.height >= 2, "visible request rows: {list:?}");
    app.mouse(
        MouseEventKind::Down(crossterm::event::MouseButton::Left),
        list.x,
        list.y,
    );
    assert_eq!(app.inbox.inbox_editor.text(), "default-A");
    app.mouse(
        MouseEventKind::Down(crossterm::event::MouseButton::Left),
        list.x,
        list.y + 1,
    );
    assert_eq!(app.inbox.inbox_index, 1);
    assert_eq!(app.inbox.inbox_request, Some("B".into()));
    assert_eq!(app.inbox.inbox_editor.text(), "default-B");
    app.key(code(CrosstermKeyCode::Enter));
    screen(&mut app, 60, 30);
    app.paste("edit-B");
    assert_eq!(app.inbox.inbox_editor.text(), "default-Bedit-B");

    let input = app.hit_rects.input_rect;
    app.mouse(
        MouseEventKind::Down(crossterm::event::MouseButton::Left),
        input.x + 2,
        input.y + 1,
    );
    assert_eq!(app.focus, Focus::Input);
}

#[test]
fn inbox_wheel_scrolls_without_selection_and_the_next_key_reveals_selection() {
    let mut app = app();
    app.inbox.requests = (0..12)
        .map(|n| text_request(&format!("{n:02}"), "agent-a"))
        .collect();
    app.open_inbox();
    screen(&mut app, 120, 16);
    let list = app.hit_rects.inbox_list_rect;
    app.mouse(MouseEventKind::ScrollDown, list.x, list.y);
    screen(&mut app, 120, 16);
    assert!(app.inbox.inbox_scroll > 0);
    assert_eq!(app.inbox.inbox_index, 0, "the wheel only scrolls");

    app.key(KeyEvent::new(CrosstermKeyCode::Right, KeyModifiers::ALT));
    assert_eq!(app.inbox.inbox_index, 1);
    screen(&mut app, 120, 16);
    assert_eq!(
        app.inbox.inbox_scroll, 1,
        "request navigation reveals selection"
    );
}

#[test]
fn narrow_tree_selects_folds_and_opens_the_transcript() {
    let mut app = nested_app();
    app.focus = Focus::Tree;
    screen(&mut app, 40, 20);
    // h/l (and ←/→) fold and unfold; Enter never folds on a narrow screen.
    app.key(key('h'));
    let folded = screen(&mut app, 40, 20);
    assert!(!folded.contains("worker-1"), "{folded}");
    app.key(code(CrosstermKeyCode::Right));
    assert!(screen(&mut app, 40, 20).contains("sub-1"));
    app.key(key('j'));
    assert_eq!(app.selected, Some("worker-1".into()));
    app.key(code(CrosstermKeyCode::Left));
    assert!(!screen(&mut app, 40, 20).contains("sub-1"));
    app.key(key('l'));
    assert!(screen(&mut app, 40, 20).contains("sub-1"));
    // Enter opens the selected agent's transcript, parent or not.
    app.key(key('k'));
    assert_eq!(app.selected, Some("director".into()));
    app.key(code(CrosstermKeyCode::Enter));
    assert_eq!(app.focus, Focus::Transcript);
    let shown = screen(&mut app, 40, 20);
    assert!(
        !shown.lines().last().unwrap().contains("TRANSCRIPT"),
        "footer: {shown}"
    );
    assert!(
        shown.contains("director"),
        "the selected agent remains identified: {shown}"
    );
    // Esc goes back to the tree.
    app.key(code(CrosstermKeyCode::Esc));
    assert_eq!(app.focus, Focus::Tree);
    assert!(screen(&mut app, 40, 20).contains("Agents"));
}

#[test]
fn wide_enter_still_folds_and_esc_keeps_the_transcript() {
    let mut app = nested_app();
    app.focus = Focus::Tree;
    screen(&mut app, 120, 30);
    app.key(code(CrosstermKeyCode::Enter));
    assert_eq!(app.focus, Focus::Tree);
    assert!(app.collapsed.contains(&AgentId::from("director")));
    app.key(key('l'));
    assert!(app.collapsed.is_empty());
    app.focus = Focus::Transcript;
    screen(&mut app, 120, 30);
    app.key(code(CrosstermKeyCode::Esc));
    assert_eq!(app.focus, Focus::Transcript);
}

#[test]
fn narrow_clicks_hit_the_rows_drawn() {
    let mut app = nested_app();
    app.focus = Focus::Tree;
    let rendered = screen(&mut app, 60, 30);
    let (y, x) = tree_column(&rendered, "sub-1");
    // A tap on a row opens that agent's transcript.
    app.mouse(
        MouseEventKind::Down(crossterm::event::MouseButton::Left),
        x as u16,
        y as u16,
    );
    assert_eq!(app.selected, Some("sub-1".into()));
    assert_eq!(app.focus, Focus::Transcript);
    let rendered = screen(&mut app, 60, 30);
    assert!(
        !rendered.lines().last().unwrap().contains("TRANSCRIPT"),
        "footer: {rendered}"
    );
    assert_eq!(app.hit_rects.tree_rect, Rect::default());
    app.key(code(CrosstermKeyCode::Esc));
    let rendered = screen(&mut app, 60, 30);
    let (y, x) = tree_column(&rendered, "solo");
    app.mouse(
        MouseEventKind::Down(crossterm::event::MouseButton::Left),
        x as u16,
        y as u16,
    );
    assert_eq!(app.selected, Some("solo".into()));
    assert_eq!(app.focus, Focus::Transcript);
    screen(&mut app, 60, 30);
    // Where tree rows were drawn a click now reaches the transcript.
    let transcript = app.hit_rects.transcript_inner;
    app.mouse(
        MouseEventKind::Down(crossterm::event::MouseButton::Left),
        transcript.x + 1,
        transcript.y + 1,
    );
    assert_eq!(app.focus, Focus::Transcript);
    assert_eq!(app.selected, Some("solo".into()));
    // A click on the input focuses it; the transcript stays.
    let input = app.hit_rects.input_rect;
    app.mouse(
        MouseEventKind::Down(crossterm::event::MouseButton::Left),
        input.x + 2,
        input.y + 1,
    );
    assert_eq!(app.focus, Focus::Input);
    let rendered = screen(&mut app, 60, 30);
    assert!(
        !rendered.lines().last().unwrap().contains("INPUT"),
        "footer: {rendered}"
    );
    assert!(
        app.hit_rects.transcript_inner.height > 0,
        "the transcript stays visible"
    );
    // Header rows identify the selection but no longer act as agent tabs.
    app.mouse(
        MouseEventKind::Down(crossterm::event::MouseButton::Left),
        12,
        0,
    );
    assert_eq!(app.selected, Some("solo".into()));
    assert_eq!(app.focus, Focus::Input);
}

#[test]
fn the_wheel_scrolls_the_tree_in_both_layouts() {
    for (width, height) in [(40, 14), (120, 14)] {
        let mut app = app();
        app.agents = (0..30).map(|n| row(&format!("agent-{n:02}"))).collect();
        app.selected = Some("agent-00".into());
        app.focus = Focus::Tree;
        screen(&mut app, width, height);
        let tree = app.hit_rects.tree_rect;
        app.mouse(MouseEventKind::ScrollDown, tree.x + 2, tree.y + 2);
        app.mouse(MouseEventKind::ScrollDown, tree.x + 2, tree.y + 2);
        let rendered = screen(&mut app, width, height);
        assert_eq!(app.tree_scroll, 6, "{width}: {rendered}");
        assert!(rendered.contains("agent-06"), "{rendered}");
        assert!(!rendered.contains("│· agent-00"), "{rendered}");
        assert_eq!(
            app.selected,
            Some("agent-00".into()),
            "the wheel only scrolls"
        );
        // A tap on a scrolled row picks the row drawn there.
        let (y, x) = tree_column(&rendered, "agent-07");
        app.mouse(
            MouseEventKind::Down(crossterm::event::MouseButton::Left),
            x as u16,
            y as u16,
        );
        assert_eq!(app.selected, Some("agent-07".into()), "{width}");
        app.focus = Focus::Tree;
        app.mouse(MouseEventKind::ScrollUp, tree.x + 2, tree.y + 2);
        screen(&mut app, width, height);
        assert_eq!(app.tree_scroll, 3, "{width}");
        // A key brings the selection back into view.
        for _ in 0..3 {
            app.mouse(MouseEventKind::ScrollDown, tree.x + 2, tree.y + 2);
        }
        let rendered = screen(&mut app, width, height);
        let in_tree =
            |r: &str, name: &str| r.lines().any(|l| l.starts_with('│') && l.contains(name));
        assert!(!in_tree(&rendered, "agent-07"), "{width}: {rendered}");
        app.key(key('j'));
        let rendered = screen(&mut app, width, height);
        assert!(in_tree(&rendered, "agent-08"), "{width}: {rendered}");
    }
}

#[test]
fn narrow_help_is_one_column_that_scrolls() {
    let mut app = nested_app();
    app.popup.help = true;
    let rendered = screen(&mut app, 40, 20);
    assert!(rendered.contains("Keys"), "{rendered}");
    assert!(rendered.contains("next pane / focus pane"), "{rendered}");
    assert!(!rendered.contains("decline"), "{rendered}");
    for _ in 0..60 {
        app.key(key('j'));
        screen(&mut app, 40, 20);
    }
    let rendered = screen(&mut app, 40, 20);
    assert!(app.popup.help_scroll > 0);
    assert!(
        rendered.contains("decline"),
        "scrolled to the inbox keys: {rendered}"
    );
    assert!(!rendered.contains("next pane / focus pane"), "{rendered}");
    for expected in [
        "Leader (space + key)",
        "space x, then y",
        "     kill (confirm; parked: stop)",
    ] {
        assert!(rendered.contains(expected), "{expected}: {rendered}");
    }
    app.key(code(CrosstermKeyCode::Esc));
    assert!(!app.popup.help);
    assert_eq!(app.popup.help_scroll, 0);
    // Wide terminals keep the two-column overlay.
    app.popup.help = true;
    let rendered = screen(&mut app, 120, 30);
    assert!(rendered.contains("fold/unfold subagents"), "{rendered}");
    assert!(rendered.contains("back to agents (narrow)"), "{rendered}");
}

#[test]
fn a_short_narrow_terminal_keeps_tree_rows_and_the_input() {
    let mut app = nested_app();
    app.focus = Focus::Tree;
    app.editor.set_text("DRAFT-TEXT");
    let rendered = screen(&mut app, 60, 12);
    assert!(rendered.contains("director"), "{rendered}");
    assert!(rendered.contains("DRAFT-TEXT"), "{rendered}");
    assert!(
        app.hit_rects.input_rect.height >= 3,
        "{:?}",
        app.hit_rects.input_rect
    );
    // Moving past the visible rows scrolls the tree.
    for _ in 0..3 {
        app.key(key('j'));
    }
    let rendered = screen(&mut app, 60, 12);
    assert!(rendered.contains("solo"), "{rendered}");
}

fn popup_buffer(app: &mut App, width: u16, height: u16) -> ratatui::buffer::Buffer {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| app.draw(frame)).unwrap();
    terminal.backend().buffer().clone()
}

// Literal content and selection expectations come from the callers, not from
// popup_rows or the production window/geometry constants.
fn assert_popup_output(
    buffer: &ratatui::buffer::Buffer,
    area: Rect,
    title: &str,
    rows: &[&str],
    selected: Option<usize>,
) {
    assert_eq!(usize::from(area.height - 2), rows.len());
    let inner_width = usize::from(area.width - 2);
    let top: String = (area.x..area.right())
        .map(|x| buffer[(x, area.y)].symbol())
        .collect();
    let title: String = title.chars().take(inner_width).collect();
    assert_eq!(top, format!("┌{title:─<inner_width$}┐"));
    let bottom: String = (area.x..area.right())
        .map(|x| buffer[(x, area.bottom() - 1)].symbol())
        .collect();
    assert_eq!(bottom, format!("└{}┘", "─".repeat(inner_width)));
    for (row, expected) in rows.iter().enumerate() {
        let y = area.y + 1 + row as u16;
        let actual: String = (area.x + 1..area.right() - 1)
            .map(|x| buffer[(x, y)].symbol())
            .collect();
        let clipped: String = expected.chars().take(inner_width).collect();
        assert_eq!(actual, format!("{clipped:<inner_width$}"));
        for column in 0..inner_width {
            let cell = &buffer[(area.x + 1 + column as u16, y)];
            assert_eq!(cell.bg, Color::Reset);
            assert_eq!(
                cell.modifier.contains(Modifier::REVERSED),
                selected == Some(row) && column < clipped.chars().count(),
                "row {row}, column {column}: {cell:?}"
            );
        }
        for x in [area.x, area.right() - 1] {
            assert_eq!(buffer[(x, y)].symbol(), "│");
            assert_eq!(buffer[(x, y)].fg, Color::Cyan);
            assert_eq!(buffer[(x, y)].modifier, Modifier::empty());
        }
    }
}

#[test]
fn slash_popup_literal_rows_preserve_exact_first_order_description_styles_and_selection() {
    for (width, height, area) in [
        (120, 30, Rect::new(40, 21, 80, 5)),
        (60, 20, Rect::new(0, 11, 60, 5)),
        (40, 20, Rect::new(0, 11, 40, 5)),
        (20, 20, Rect::new(0, 11, 20, 5)),
    ] {
        for (index, selected) in [(1, 1), (99, 2)] {
            for chosen in [false, true] {
                let mut app = slash_app();
                let mut catalog = commands(&[
                    ("copy-diff", "prompt"),
                    ("copy", "copy"),
                    ("compact", "compact"),
                    ("copy-tree", "prompt"),
                ]);
                catalog[3].description = None;
                app.popup.commands.insert("agent-a".into(), catalog);
                app.editor.set_text("/copy");
                app.popup.slash_index = index;
                app.popup.slash_chosen = chosen;
                let buffer = popup_buffer(&mut app, width, height);
                assert_eq!(app.hit_rects.slash_popup, Some((area, 0)));
                assert_eq!(
                    (app.popup.slash_index, app.popup.slash_chosen),
                    (index, chosen)
                );
                assert_popup_output(
                    &buffer,
                    area,
                    " Commands · ↑/↓ choose · tab complete · enter run ",
                    &[
                        " /copy  copy help",
                        " /copy-diff  copy-diff help",
                        " /copy-tree  ",
                    ],
                    Some(selected),
                );
                for (row, name_width) in [(0, 7), (1, 12), (2, 12)] {
                    for column in 0..name_width {
                        let cell = &buffer[(area.x + 1 + column, area.y + 1 + row)];
                        assert_eq!(cell.fg, Color::Cyan);
                        assert!(!cell.modifier.contains(Modifier::DIM));
                    }
                    let description = &buffer[(area.x + 1 + name_width, area.y + 1 + row)];
                    assert_eq!(description.fg, Color::Reset);
                    assert!(description.modifier.contains(Modifier::DIM));
                }
            }
        }
    }
}

#[test]
fn path_popup_literal_rows_preserve_listing_order_prefixes_and_file_directory_styles() {
    let root = tempfile::tempdir().unwrap();
    for (width, height, area) in [
        (120, 30, Rect::new(40, 21, 80, 5)),
        (60, 20, Rect::new(0, 11, 60, 5)),
        (40, 20, Rect::new(0, 11, 40, 5)),
        (20, 20, Rect::new(0, 11, 20, 5)),
    ] {
        for (text, expected) in [
            ("@", [" zeta.rs ", " docs/ ", " alpha-long-file-name.rs "]),
            (
                "@./",
                [" ./zeta.rs ", " ./docs/ ", " ./alpha-long-file-name.rs "],
            ),
        ] {
            for (index, selected) in [(1, 1), (99, 2)] {
                let mut app = at_app(root.path());
                app.editor.set_text(text);
                let (_, query) = app.at_query().unwrap();
                app.popup.listings.insert(
                    query.source,
                    Listing::Ready(
                        ["zeta.rs", "docs/", "alpha-long-file-name.rs"]
                            .map(|path| Entry { path: path.into() })
                            .to_vec(),
                    ),
                );
                app.popup.slash_index = index;
                let buffer = popup_buffer(&mut app, width, height);
                assert_eq!(app.hit_rects.slash_popup, Some((area, 0)));
                assert_eq!(
                    app.popup.slash_index, index,
                    "drawing must not clamp stored selection"
                );
                assert!(
                    !app.popup.slash_chosen,
                    "highlight does not imply an explicit choice"
                );
                assert_popup_output(
                    &buffer,
                    area,
                    " Files · ↑/↓ choose · tab/enter insert · esc close ",
                    &expected,
                    Some(selected),
                );
                for (row, text) in expected.iter().enumerate() {
                    for column in 0..text.len().min(usize::from(area.width - 2)) {
                        let cell = &buffer[(area.x + 1 + column as u16, area.y + 1 + row as u16)];
                        assert_eq!(cell.fg, if row == 1 { Color::Cyan } else { Color::Reset });
                        assert!(!cell.modifier.contains(Modifier::DIM));
                    }
                }
            }
        }
    }
}

fn overflowing_popup(root: &std::path::Path, paths: bool) -> App {
    if paths {
        path_navigation_app(
            root,
            &[
                "c00", "c01", "c02", "c03", "c04", "c05", "c06", "c07", "c08", "c09", "c10", "c11",
            ],
        )
    } else {
        let mut app = slash_app();
        app.editor.set_text("/");
        app.popup.commands.insert(
            "agent-a".into(),
            commands(&[
                ("c00", "prompt"),
                ("c01", "prompt"),
                ("c02", "prompt"),
                ("c03", "prompt"),
                ("c04", "prompt"),
                ("c05", "prompt"),
                ("c06", "prompt"),
                ("c07", "prompt"),
                ("c08", "prompt"),
                ("c09", "prompt"),
                ("c10", "prompt"),
                ("c11", "prompt"),
            ]),
        );
        app
    }
}

#[test]
fn both_popup_windows_preserve_literal_overflow_starts_clipping_and_scroll_policy() {
    let root = tempfile::tempdir().unwrap();
    for paths in [false, true] {
        let (title, expected) = if paths {
            (
                " Files · ↑/↓ choose · tab/enter insert · esc close ",
                [
                    " c00 ", " c01 ", " c02 ", " c03 ", " c04 ", " c05 ", " c06 ", " c07 ",
                    " c08 ", " c09 ", " c10 ", " c11 ",
                ],
            )
        } else {
            (
                " Commands · ↑/↓ choose · tab complete · enter run ",
                [
                    " /c00  c00 help",
                    " /c01  c01 help",
                    " /c02  c02 help",
                    " /c03  c03 help",
                    " /c04  c04 help",
                    " /c05  c05 help",
                    " /c06  c06 help",
                    " /c07  c07 help",
                    " /c08  c08 help",
                    " /c09  c09 help",
                    " /c10  c10 help",
                    " /c11  c11 help",
                ],
            )
        };
        for (width, height, area, visible) in [
            (120, 30, Rect::new(40, 16, 80, 10), 8),
            (60, 20, Rect::new(0, 6, 60, 10), 8),
            (120, 12, Rect::new(40, 2, 80, 6), 4),
            (60, 12, Rect::new(0, 2, 60, 6), 4),
        ] {
            for (index, first, selected_row) in
                [(0, 0, 0), (7, 0, 7), (8, 1, 7), (9, 2, 7), (99, 4, 7)]
            {
                let mut app = overflowing_popup(root.path(), paths);
                app.popup.slash_index = index;
                let buffer = popup_buffer(&mut app, width, height);
                assert_eq!(app.hit_rects.slash_popup, Some((area, first)));
                assert_eq!(app.hit_rects.input_rect.y, area.bottom());
                assert_eq!(app.popup.slash_index, index);
                assert_popup_output(
                    &buffer,
                    area,
                    title,
                    &expected[first..first + visible],
                    (selected_row < visible).then_some(selected_row),
                );
                // Wheel events still scroll the transcript, not the popup's selection.
                let scroll = app.transcript_state.transcript.scroll;
                app.mouse(MouseEventKind::ScrollDown, area.x + 2, area.y + 1);
                assert_eq!(app.transcript_state.transcript.scroll, scroll + 3);
                app.mouse(MouseEventKind::ScrollUp, area.x + 2, area.y + 1);
                assert_eq!(app.transcript_state.transcript.scroll, scroll);
                assert_eq!(app.popup.slash_index, index);
                assert!(!app.popup.slash_chosen);
            }
        }
        // Keyboard movement still rewindows identically in either direction.
        let mut app = overflowing_popup(root.path(), paths);
        app.popup.slash_index = 7;
        app.key(code(CrosstermKeyCode::Down));
        popup_buffer(&mut app, 120, 30);
        assert_eq!(
            app.hit_rects.slash_popup,
            Some((Rect::new(40, 16, 80, 10), 1))
        );
        app.key(code(CrosstermKeyCode::Up));
        popup_buffer(&mut app, 120, 30);
        assert_eq!(
            app.hit_rects.slash_popup,
            Some((Rect::new(40, 16, 80, 10), 0))
        );
    }
}

#[test]
fn popup_hit_boundaries_keep_border_and_clipped_row_click_offsets_for_both_families() {
    let root = tempfile::tempdir().unwrap();
    for paths in [false, true] {
        for (width, height, area, last_visible) in [
            (120, 30, Rect::new(40, 16, 80, 10), 9),
            (60, 20, Rect::new(0, 6, 60, 10), 9),
            (120, 12, Rect::new(40, 2, 80, 6), 5),
            (60, 12, Rect::new(0, 2, 60, 6), 5),
        ] {
            let mut clicks = vec![
                (area.x + 2, area.y, Some(2)), // Top border retains its row-zero mapping.
                (area.x, area.y + 1, Some(2)),
                (area.right() - 1, area.y + 2, Some(3)),
                (area.x + 2, area.bottom() - 2, Some(last_visible)),
                (area.x + 2, area.bottom() - 1, None),
                (area.right(), area.y + 1, None),
                (area.x + 2, area.y - 1, None),
                (area.x + 2, area.bottom(), None),
            ];
            if area.x > 0 {
                clicks.push((area.x - 1, area.y + 1, None));
            }
            for (x, y, selected) in clicks {
                let mut app = overflowing_popup(root.path(), paths);
                app.popup.slash_index = 9;
                popup_buffer(&mut app, width, height);
                assert_eq!(app.hit_rects.slash_popup, Some((area, 2)));
                app.mouse(
                    MouseEventKind::Down(crossterm::event::MouseButton::Left),
                    x,
                    y,
                );
                assert_eq!(
                    app.popup.slash_index,
                    selected.unwrap_or(9),
                    "{paths} {x},{y}"
                );
                assert_eq!(app.popup.slash_chosen, selected.is_some());
                if area.contains(Position::new(x, y)) {
                    assert_eq!(
                        app.focus,
                        Focus::Input,
                        "popup click must not reach transcript"
                    );
                }
                if let Some(index) = selected {
                    app.key(code(CrosstermKeyCode::Tab));
                    let expected = if paths {
                        format!("@c{index:02} ")
                    } else {
                        format!("/c{index:02}")
                    };
                    assert_eq!(
                        app.editor.text(),
                        expected,
                        "click must complete the displayed match"
                    );
                    assert!(app.pending.is_none());
                }
            }
        }
    }
}

#[test]
fn popup_empty_loading_waiting_and_error_rows_keep_distinct_literal_output() {
    let root = tempfile::tempdir().unwrap();
    for (width, height, area) in [
        (120, 30, Rect::new(40, 23, 80, 3)),
        (60, 20, Rect::new(0, 13, 60, 3)),
        (40, 20, Rect::new(0, 13, 40, 3)),
    ] {
        for (state, expected) in [
            (0, "  Loading slash commands…"),
            (1, "  no matching command"),
            (2, "  Loading slash commands…"),
            (3, "  Loading slash commands…"),
            (4, "  Listing files…"),
            (5, "  no matching path"),
            (6, "  permission denied"),
        ] {
            let paths = state >= 4;
            let mut app = if paths {
                path_navigation_app(root.path(), &[])
            } else {
                let mut app = app();
                app.focus = Focus::Input;
                app.editor.set_text("/missing");
                app
            };
            // Put real transcript text behind the overlay: padded popup cells
            // must be cleared, not leak the previously rendered prose/styles.
            app.hydrated(
                None,
                page(
                    vec![say("agent-a", 1, "underlay", &"UNDERLAY ".repeat(500))],
                    Some(cursor(1)),
                    None,
                ),
            );
            app.transcript_state
                .transcript
                .sync(app.transcript_state.model.entries());
            match state {
                1 => {
                    app.popup.commands.insert("agent-a".into(), vec![]);
                }
                2 | 3 => {
                    app.key(code(CrosstermKeyCode::Enter));
                    assert_eq!(
                        app.status,
                        "Loading slash commands…; the command runs once they arrive"
                    );
                    if state == 3 {
                        app.complete(Completion::Commands {
                            id: "agent-a".into(),
                            result: Err("catalog failed".into()),
                        });
                        assert_eq!(app.status, "Slash commands unavailable: catalog failed");
                    }
                }
                4 => app.popup.listings.clear(),
                6 => {
                    let (_, query) = app.at_query().unwrap();
                    app.popup
                        .listings
                        .insert(query.source, Listing::Failed("permission denied".into()));
                }
                _ => {}
            }
            app.popup.slash_index = 99;
            let status = app.status.clone();
            let draft = app.editor.text();
            let buffer = popup_buffer(&mut app, width, height);
            assert_eq!(app.hit_rects.slash_popup, Some((area, 0)));
            assert_popup_output(
                &buffer,
                area,
                if paths {
                    " Files · ↑/↓ choose · tab/enter insert · esc close "
                } else {
                    " Commands · ↑/↓ choose · tab complete · enter run "
                },
                &[expected],
                None,
            );
            for column in 0..expected.chars().count() {
                let cell = &buffer[(area.x + 1 + column as u16, area.y + 1)];
                assert_eq!(cell.fg, Color::Reset);
                assert_eq!(cell.modifier, Modifier::empty());
            }
            for y in [area.y, area.y + 1, area.bottom() - 1] {
                app.mouse(
                    MouseEventKind::Down(crossterm::event::MouseButton::Left),
                    area.x + 2,
                    y,
                );
                assert_eq!(app.popup.slash_index, 99);
                assert!(!app.popup.slash_chosen);
                assert_eq!(app.focus, Focus::Input);
            }
            assert_eq!(app.status, status);
            assert_eq!(app.editor.text(), draft);
        }
    }
}

#[test]
fn both_popups_clear_stale_hit_rects_when_closed_or_too_short_to_draw() {
    let root = tempfile::tempdir().unwrap();
    for paths in [false, true] {
        for width in [60, 120] {
            let mut app = overflowing_popup(root.path(), paths);
            popup_buffer(&mut app, width, 20);
            assert!(app.hit_rects.slash_popup.is_some());
            popup_buffer(&mut app, width, 8);
            assert!(
                app.hit_rects.slash_popup.is_none(),
                "two transcript rows cannot fit a popup"
            );
            popup_buffer(&mut app, width, 20);
            assert!(app.hit_rects.slash_popup.is_some());
            app.editor.set_text("ordinary text");
            popup_buffer(&mut app, width, 20);
            assert!(app.hit_rects.slash_popup.is_none());
        }
    }
}

#[test]
fn slash_popup_stays_between_the_transcript_and_input_in_both_layouts() {
    let many = commands(&[
        ("compact", "compact"),
        ("copy", "copy"),
        ("model", "model"),
        ("thinking", "thinking"),
        ("session", "session"),
        ("export", "export"),
        ("name", "name"),
        ("write", "prompt"),
    ]);
    for (width, height) in [(120, 12), (60, 12)] {
        let mut app = slash_app();
        app.popup.commands.insert("agent-a".into(), many.clone());
        app.key(key('/'));
        screen(&mut app, width, height);
        let (popup, _) = app.hit_rects.slash_popup.expect("slash popup drawn");
        assert!(
            popup.y >= app.hit_rects.transcript_inner.y,
            "popup must not cover the agent header: {popup:?}, transcript {:?}",
            app.hit_rects.transcript_inner
        );
        assert_eq!(
            popup.y + popup.height,
            app.hit_rects.input_rect.y,
            "popup ends at the input boundary"
        );
    }
}

#[test]
fn slash_loading_status_and_popup_render_exactly() {
    for (width, height) in [(120, 30), (60, 20)] {
        let mut app = app();
        app.focus = Focus::Input;
        app.editor.set_text("/command");
        app.set_status("previous status".into());

        // Drawing the loading popup alone must not set the status.
        screen(&mut app, width, height);
        assert_eq!(app.status, "previous status");
        assert_eq!(app.status_kind, StatusKind::Message);

        app.key(code(CrosstermKeyCode::Tab));
        assert!(app.popup.commands_due);
        assert_eq!(app.status, "Loading slash commands…");
        assert_eq!(app.status_kind, StatusKind::Message);

        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| app.draw(frame)).unwrap();
        let buffer = terminal.backend().buffer();
        let (popup, _) = app.hit_rects.slash_popup.expect("loading popup drawn");
        let popup_row: String = (popup.x + 1..popup.x + popup.width - 1)
            .map(|x| buffer[(x, popup.y + 1)].symbol())
            .collect();
        assert_eq!(
            popup_row,
            format!(
                "{:<width$}",
                "  Loading slash commands…",
                width = usize::from(popup.width - 2)
            )
        );
        let footer: String = (0..width)
            .map(|x| buffer[(x, height - 1)].symbol())
            .collect();
        assert_eq!(footer.trim_end(), "✉ Loading slash commands…");
    }
}

#[test]
fn slash_loading_and_path_completion_preserve_unicode_whitespace() {
    let mut app = app();
    app.focus = Focus::Input;
    app.editor.set_text("/command");
    assert!(screen(&mut app, 120, 30).contains("Loading slash commands…"));

    for text in ["/command argument", "/command\u{2003}argument"] {
        app.editor.set_text(text);
        let rendered = screen(&mut app, 120, 30);
        assert!(
            !rendered.contains("Loading slash commands…"),
            "arguments must not show the bare-prefix loading row: {rendered}"
        );
    }

    let root = tempfile::tempdir().unwrap();
    let mut app = at_app(root.path());
    app.editor.set_text("/command\u{2003}@src");
    assert!(
        app.at_query().is_some(),
        "Unicode whitespace makes @src a path token after the slash prefix"
    );
}

#[test]
fn narrow_overlays_and_popups_still_draw() {
    let mut app = nested_app();
    app.focus = Focus::Tree;
    app.popup.help = true;
    let rendered = screen(&mut app, 40, 20);
    assert!(rendered.contains("Keys"), "{rendered}");
    app.popup.help = false;
    app.inbox.requests = vec![text_request("A", "director")];
    app.open_inbox();
    let rendered = screen(&mut app, 40, 20);
    assert!(rendered.contains("question-A"), "{rendered}");
    app.focus = Focus::Input;
    app.key(key('/'));
    let rendered = screen(&mut app, 40, 20);
    assert!(
        rendered.contains("Loading slash commands"),
        "the popup sits over the transcript: {rendered}"
    );
    assert!(app.hit_rects.slash_popup.is_some());
}

struct FakeHost {
    events: Sender<&'static str>,
    subscribe_gate: Option<Receiver<()>>,
    snapshot_gate: Option<Receiver<()>>,
    send_gate: Option<Receiver<()>>,
    send_error: bool,
    notes: Option<Receiver<Notification>>,
}
struct FakeSubscription(Option<Receiver<Notification>>);
impl Subscription for FakeSubscription {
    fn next(&mut self) -> Result<Notification, String> {
        match &self.0 {
            Some(rx) => rx.recv().map_err(|_| "closed".into()),
            None => {
                std::thread::park();
                Err("closed".into())
            }
        }
    }
}
struct FakeJob {
    events: Sender<&'static str>,
    gate: Option<Receiver<()>>,
}
impl ActionJob for FakeJob {
    fn prepare(&mut self) -> Result<ForegroundAction, String> {
        self.events.send("prepare").unwrap();
        if let Some(gate) = self.gate.take() {
            let _ = gate.recv();
        }
        let events = self.events.clone();
        Ok(Box::new(move || {
            events.send("foreground").unwrap();
            Ok(())
        }))
    }
    fn finish(&mut self, result: Result<(), String>) -> Result<String, String> {
        self.events.send("finish").unwrap();
        result.map(|()| "lease retained".into())
    }
}
impl Host for FakeHost {
    fn subscribe(&mut self, _: BTreeMap<AgentId, Cursor>) -> Result<Box<dyn Subscription>, String> {
        self.events.send("subscribe").unwrap();
        if let Some(gate) = self.subscribe_gate.take() {
            gate.recv().unwrap();
        }
        Ok(Box::new(FakeSubscription(self.notes.take())))
    }
    fn snapshot(&mut self) -> Result<Snapshot, String> {
        self.events.send("snapshot").unwrap();
        if let Some(gate) = self.snapshot_gate.take() {
            gate.recv().unwrap();
        }
        Ok(Snapshot {
            agents: vec![row("agent-a"), row("agent-b")],
            ..Snapshot::default()
        })
    }
    fn transcript(
        &mut self,
        _: &AgentId,
        _: Option<TranscriptPosition>,
    ) -> Result<TranscriptPage, String> {
        self.events.send("transcript").unwrap();
        Ok(page(vec![], None, None))
    }
    fn send(&mut self, _: &AgentId, _: String, _: SendMode) -> Result<(), String> {
        self.events.send("send").unwrap();
        if let Some(gate) = self.send_gate.take() {
            gate.recv().unwrap();
        }
        if self.send_error {
            Err("ambiguous transport failure".into())
        } else {
            Ok(())
        }
    }
    fn interrupt(&mut self, _: &AgentId) -> Result<Vec<String>, String> {
        self.events.send("interrupt").unwrap();
        Ok(Vec::new())
    }
    fn dequeue(&mut self, _: &AgentId) -> Result<Vec<String>, String> {
        self.events.send("dequeue").unwrap();
        Ok(Vec::new())
    }
    fn stop(&mut self, _: &AgentId, mode: StopMode) -> Result<Lifecycle, String> {
        self.events.send("stop").unwrap();
        Ok(match mode {
            StopMode::Park => Lifecycle::Parked { auto: None },
            StopMode::Kill => Lifecycle::Stopped(demi_protocol::agent::StopReason::User),
        })
    }
    fn resume(&mut self, id: &AgentId) -> Result<(), String> {
        self.events.send("resume").unwrap();
        if id.0 == "agent-b" {
            Err("the agent is running".into())
        } else {
            Ok(())
        }
    }
    fn respond(&mut self, _: &RequestId, _: InteractionResponse) -> Result<(), String> {
        Ok(())
    }
    fn commands(&mut self, _: &AgentId) -> Result<Vec<AgentCommand>, String> {
        Err("command discovery is unavailable".into())
    }
    fn compact(&mut self, _: &AgentId, _: Option<String>) -> Result<CompactResult, String> {
        Err("compaction is unavailable".into())
    }
    fn configure(
        &mut self,
        _: &AgentId,
        _: Option<String>,
        _: Option<String>,
    ) -> Result<ConfigureResult, String> {
        Err("model configuration is unavailable".into())
    }
    fn models(&mut self, _: &AgentId) -> Result<ModelsResult, String> {
        Err("model discovery is unavailable".into())
    }
    fn control(&mut self, _: &AgentId, _: AgentControl) -> Result<AgentControlResult, String> {
        Err("session control is unavailable".into())
    }
    fn presence(&mut self, _: TuiPresenceParams) -> Result<(), String> {
        Ok(())
    }
    fn action(&mut self, _: HostAction) -> Result<Box<dyn ActionJob>, String> {
        Ok(Box::new(FakeJob {
            events: self.events.clone(),
            gate: self.send_gate.take(),
        }))
    }
}
fn pump_until(app: &mut App, worker: &Worker, predicate: impl Fn(&App) -> bool) {
    let end = Instant::now() + Duration::from_secs(3);
    while !predicate(app) {
        app.pump(worker);
        assert!(
            Instant::now() < end,
            "host did not complete: {}",
            app.status
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn async_pending_send_survives_subscribe_in_flight_and_cannot_be_duplicated() {
    let (events, rx) = mpsc::channel();
    let (release_subscribe, subscribe_gate) = mpsc::channel();
    let (release_send, send_gate) = mpsc::channel();
    let worker = Worker::start(FakeHost {
        events,
        subscribe_gate: Some(subscribe_gate),
        snapshot_gate: None,
        send_gate: Some(send_gate),
        send_error: false,
        notes: None,
    })
    .unwrap();
    let mut app = App::default();
    app.pump(&worker);
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(1)).unwrap(),
        "subscribe"
    );
    app.selected = Some("agent-a".into());
    app.focus = Focus::Input;
    app.paste("original");
    app.key(code(CrosstermKeyCode::Enter));
    app.key(code(CrosstermKeyCode::Enter));
    assert_eq!(app.editor.text(), "original");
    release_subscribe.send(()).unwrap();
    pump_until(&mut app, &worker, |a| a.pending.is_none());
    assert_eq!(rx.recv_timeout(Duration::from_secs(1)).unwrap(), "send");
    app.paste(" new draft");
    app.key(code(CrosstermKeyCode::Enter));
    assert!(
        app.pending.is_none(),
        "duplicate queued while send in flight"
    );
    release_send.send(()).unwrap();
    pump_until(&mut app, &worker, |a| !a.mutation_pending);
    assert_eq!(app.editor.text(), "original new draft");
    assert!(!rx.try_iter().any(|e| e == "send"));
}

#[test]
fn only_confirmed_exact_draft_is_cleared_and_failures_are_not_retried() {
    for error in [false, true] {
        let (events, rx) = mpsc::channel();
        let worker = Worker::start(FakeHost {
            events,
            subscribe_gate: None,
            snapshot_gate: None,
            send_gate: None,
            send_error: error,
            notes: None,
        })
        .unwrap();
        let mut app = app();
        app.focus = Focus::Input;
        app.paste("draft");
        app.key(code(CrosstermKeyCode::Enter));
        pump_until(&mut app, &worker, |a| !a.mutation_pending);
        assert_eq!(app.editor.text(), if error { "draft" } else { "" });
        for _ in 0..20 {
            app.pump(&worker);
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(rx.try_iter().filter(|e| *e == "send").count(), 1);
    }
}

#[test]
fn a_refused_session_control_keeps_its_input_draft() {
    let mut app = app();
    app.focus = Focus::Input;
    app.editor.set_text("/session");
    app.editor_revision = 3;
    app.complete(Completion::Controlled {
        id: "agent-a".into(),
        action: AgentControl::SessionStats,
        revision: 3,
        result: Err("Pi refused control".into()),
    });
    assert_eq!(app.editor.text(), "/session");
    assert!(app.status.contains("draft retained"), "{}", app.status);
}

#[test]
fn successful_session_name_control_reports_agent_and_clears_its_draft() {
    let mut app = app();
    app.focus = Focus::Input;
    app.editor.set_text("/session");
    app.editor_revision = 3;
    app.mutation_pending = true;
    app.complete(Completion::Controlled {
        id: "agent-a".into(),
        action: AgentControl::SetSessionName {
            name: "daily".into(),
        },
        revision: 3,
        result: Ok(AgentControlResult::SessionName {
            name: Some("daily".into()),
        }),
    });
    assert_eq!(app.editor.text(), "");
    assert_eq!(app.status, "Updated agent-a's session name to daily");
    assert!(!app.mutation_pending);
}

#[test]
fn old_inbox_completion_does_not_clear_another_request_or_new_draft() {
    let mut app = app();
    app.inbox.requests = vec![text_request("A", "agent-a"), text_request("B", "agent-b")];
    app.open_inbox();
    let revision = app.inbox.inbox_revision;
    app.change_request(1);
    app.paste("B draft");
    let draft = app.inbox.inbox_editor.text();
    app.complete(Completion::Responded {
        id: "A".into(),
        revision,
        result: Ok(()),
    });
    assert_eq!(app.inbox.inbox_editor.text(), draft);
    let revision = app.inbox.inbox_revision;
    app.paste(" edited");
    app.complete(Completion::Responded {
        id: "B".into(),
        revision,
        result: Ok(()),
    });
    assert!(app.inbox.inbox_editor.text().ends_with(" edited"));
}

fn cursor(seq: u64) -> Cursor {
    Cursor {
        launch: 1,
        seq,
        idx: 0,
    }
}
fn say(agent: &str, seq: u64, message: &str, text: &str) -> EventEnvelope {
    serde_json::from_value(json!({"agentId":agent,"cursor":cursor(seq),"at":seq,
        "event":{"type":"update","data":{"sessionUpdate":"agent_message_chunk",
        "content":{"type":"text","text":text},"messageId":message}}}))
    .unwrap()
}
fn tool_call(agent: &str, seq: u64, id: &str, output: &str) -> EventEnvelope {
    serde_json::from_value(json!({"agentId":agent,"cursor":cursor(seq),"at":seq,
        "event":{"type":"update","data":{"sessionUpdate":"tool_call",
        "toolCallId":id,"title":format!("bash {id}"),"kind":"execute",
        "status":"completed","content":[{"type":"content",
        "content":{"type":"text","text":output}}]}}}))
    .unwrap()
}
fn page(
    entries: Vec<EventEnvelope>,
    at: Option<Cursor>,
    before: Option<TranscriptPosition>,
) -> TranscriptPage {
    let mut t = Transcript::default();
    for e in entries {
        if let AgentEvent::Update(u) = e.event {
            t.apply(e.at, &u);
        }
    }
    serde_json::from_value(json!({"entries":t.entries(),"cursor":at,"before":before,
        "unavailableLaunches":[]}))
    .unwrap()
}
fn texts(app: &App) -> Vec<String> {
    app.transcript_state
        .model
        .entries()
        .iter()
        .map(|e| serde_json::to_value(&e.update).unwrap()["content"]["text"].to_string())
        .collect()
}

#[test]
fn pushed_rows_and_inbox_events_survive_an_in_flight_snapshot_in_order() {
    let (events, rx) = mpsc::channel();
    let (release_snapshot, snapshot_gate) = mpsc::channel();
    let (notes, feed) = mpsc::channel();
    let worker = Worker::start(FakeHost {
        events,
        subscribe_gate: None,
        snapshot_gate: Some(snapshot_gate),
        send_gate: None,
        send_error: false,
        notes: Some(feed),
    })
    .unwrap();
    let mut app = App::default();
    app.pump(&worker);
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(1)).unwrap(),
        "subscribe"
    );
    let end = Instant::now() + Duration::from_secs(2);
    loop {
        app.pump(&worker);
        if rx.try_iter().any(|event| event == "snapshot") {
            break;
        }
        assert!(Instant::now() < end, "snapshot did not start");
        std::thread::sleep(Duration::from_millis(1));
    }

    let mut busy = row("agent-b");
    busy.status = RunStatus::Thinking;
    notes.send(Notification::Row(busy.clone())).unwrap();
    notes
        .send(Notification::RowRemoved(demi_protocol::daemon::IdParams {
            id: "agent-a".into(),
        }))
        .unwrap();
    notes.send(opened(text_request("R", "agent-b"), 1)).unwrap();
    notes.send(closed("R", 2)).unwrap();
    notes.send(opened(text_request("S", "agent-b"), 3)).unwrap();
    while app.link_state.snapshot_notifications.len() < 5 {
        app.drain_feed();
        assert!(Instant::now() < end, "notifications were not drained");
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(
        app.agents.is_empty(),
        "pushes wait behind the list snapshot"
    );
    assert!(app.inbox.requests.is_empty());

    release_snapshot.send(()).unwrap();
    pump_until(&mut app, &worker, |a| {
        !a.busy && !a.link_state.snapshot_inflight
    });
    assert_eq!(app.agents, [busy]);
    assert_eq!(app.inbox.requests, [text_request("S", "agent-b")]);
    assert!(
        app.inbox
            .known_requests
            .as_ref()
            .unwrap()
            .contains(&RequestId::from("S"))
    );
    assert!(
        !app.inbox.bell,
        "the first list establishes the inbox baseline"
    );
    assert_eq!(app.selected, Some("agent-b".into()));
}

#[test]
fn newest_page_replacement_resets_renderer_state_and_returns_to_the_tail() {
    let mut app = app();
    app.transcript_state.transcript_agent = Some("agent-a".into());
    let mut initial = vec![tool_call(
        "agent-a",
        1,
        "old-id",
        "OLD_FIRST\nOLD_SECOND\nOLD_LAST",
    )];
    initial.extend((2..=101).map(|seq| {
        say(
            "agent-a",
            seq,
            &format!("old-message-{seq}"),
            &format!("ENTRY_{seq:03}"),
        )
    }));
    app.hydrated(None, page(initial, Some(cursor(101)), None));
    app.transcript_state
        .transcript
        .sync(app.transcript_state.model.entries());
    app.transcript_state.transcript.expanded.insert(0);
    app.transcript_state.transcript.focused = Some(0);
    let _ = screen(&mut app, 100, 25);
    assert!(app.transcript_state.transcript.scroll > 0);
    app.transcript_state.transcript.scroll = 0;
    assert!(screen(&mut app, 100, 25).contains("OLD_FIRST"));
    app.transcript_state.transcript.scroll = 5;

    app.rehydrate();
    app.transcript_state.hydrate_due = false;
    let mut replacement = vec![tool_call(
        "agent-a",
        1,
        "new-id",
        "NEW_FIRST\nNEW_SECOND\nNEW_LAST",
    )];
    replacement.extend((2..=101).map(|seq| {
        say(
            "agent-a",
            seq,
            &format!("new-message-{seq}"),
            &format!("LATEST_{seq:03}"),
        )
    }));
    app.hydrated(None, page(replacement, Some(cursor(101)), None));
    app.transcript_state
        .transcript
        .sync(app.transcript_state.model.entries());
    assert!(app.transcript_state.transcript.expanded.is_empty());
    assert_eq!(app.transcript_state.transcript.focused, None);
    let _ = screen(&mut app, 100, 25);
    assert_eq!(
        app.transcript_state.transcript.scroll,
        app.transcript_state
            .transcript
            .max_scroll(app.hit_rects.transcript_inner.height as usize),
        "newest-page hydration follows the tail after reconnect"
    );
    app.transcript_state.transcript.scroll = 0;
    assert!(
        !screen(&mut app, 100, 25).contains("NEW_FIRST"),
        "replacement tool is collapsed"
    );
}

#[test]
fn focus_change_resets_tail_follow_and_requests_one_hydration() {
    let (events, rx) = mpsc::channel();
    let worker = Worker::start(FakeHost {
        events,
        subscribe_gate: None,
        snapshot_gate: None,
        send_gate: None,
        send_error: false,
        notes: None,
    })
    .unwrap();
    let mut app = app();
    app.link_state.link = Link::Up;
    app.transcript_state.previous_transcript_max = 900;
    app.transcript_state.transcript.scroll = 50;
    app.transcript_state.transcript_agent = Some("agent-a".into());
    app.transcript_state.hydration = Hydration::Ready(Some(cursor(3)));
    app.selected = Some("agent-b".into());
    app.pump(&worker);
    assert_eq!(app.transcript_state.previous_transcript_max, 0);
    assert_eq!(app.transcript_state.transcript.scroll, 0);
    assert_eq!(app.transcript_state.hydration, Hydration::Loading(vec![]));
    pump_until(&mut app, &worker, |a| {
        a.transcript_state.hydration == Hydration::Ready(None)
    });
    for _ in 0..20 {
        app.pump(&worker);
        std::thread::sleep(Duration::from_millis(1));
    }
    let seen: Vec<_> = rx.try_iter().collect();
    assert_eq!(seen, ["transcript"], "one fetch, then nothing is polled");
}

#[test]
fn pushed_events_wait_for_the_page_then_apply_once_in_cursor_order() {
    let mut app = app();
    app.transcript_state.transcript_agent = Some("agent-a".into());
    // Pushed while the page is in flight: kept, then filtered by its cursor.
    app.event(say("agent-a", 2, "m1", "lo"));
    app.event(say("agent-a", 3, "m2", "next"));
    app.event(say("agent-b", 4, "m9", "elsewhere"));
    app.hydrated(
        None,
        page(
            vec![
                say("agent-a", 1, "m1", "Hel"),
                say("agent-a", 2, "m1", "lo"),
            ],
            Some(cursor(2)),
            None,
        ),
    );
    assert_eq!(texts(&app), ["\"Hello\"", "\"next\""]);
    // A replay after a reconnect repeats cursors already applied.
    app.event(say("agent-a", 3, "m2", "next"));
    app.event(say("agent-a", 5, "m2", "!"));
    assert_eq!(texts(&app), ["\"Hello\"", "\"next!\""]);
    assert_eq!(app.since(), BTreeMap::from([("agent-a".into(), cursor(5))]));
    assert!(app.transcript_state.model_changed);
    // A snapshot changed the transcript out of band: fetch it again.
    let mut marker = say("agent-a", 6, "m2", "");
    marker.event = AgentEvent::Hydrated;
    app.event(marker);
    assert!(
        app.transcript_state.hydrate_due
            && matches!(app.transcript_state.hydration, Hydration::Loading(_))
    );
    assert!(app.since().is_empty(), "nothing to resume until it is back");
    // The worker starts the queued fetch; any earlier response is stale.
    app.hydrated(None, page(vec![], Some(cursor(5)), None));
    assert!(app.transcript_state.hydrate_due);
    app.transcript_state.hydrate_due = false;
    app.hydrated(
        None,
        page(vec![say("agent-a", 6, "x", "fresh")], Some(cursor(6)), None),
    );
    assert_eq!(texts(&app), ["\"fresh\""]);
    app.notify(Notification::Resync(demi_protocol::daemon::IdParams {
        id: "agent-a".into(),
    }));
    assert!(matches!(
        app.transcript_state.hydration,
        Hydration::Loading(_)
    ));
}

#[test]
fn scrolling_above_the_page_prepends_older_history_in_place() {
    let mut app = app();
    app.transcript_state.transcript_agent = Some("agent-a".into());
    let older = TranscriptPosition {
        launch: 1,
        index: 1,
    };
    app.hydrated(
        None,
        page(
            vec![say("agent-a", 2, "m2", "new")],
            Some(cursor(2)),
            Some(older),
        ),
    );
    app.transcript_state
        .transcript
        .sync(app.transcript_state.model.entries());
    app.transcript_state.transcript.expanded.insert(0);
    app.focus = Focus::Transcript;
    screen(&mut app, 100, 30);
    app.transcript_state.transcript.scroll = 0;
    app.key(key('k'));
    assert!(
        app.transcript_state.older_due && app.status.contains("older"),
        "{}",
        app.status
    );
    app.hydrated(
        Some(older),
        page(vec![say("agent-a", 1, "m1", "old")], None, None),
    );
    assert_eq!(texts(&app), ["\"old\"", "\"new\""]);
    assert_eq!(app.transcript_state.older, None);
    assert!(
        app.transcript_state.transcript.expanded.contains(&1),
        "expansion follows its entry"
    );
    assert_eq!(app.status, "Start of history");
    // A stale older page (another position) is ignored.
    app.hydrated(
        Some(older),
        page(vec![say("agent-a", 0, "m0", "x")], None, None),
    );
    assert_eq!(texts(&app).len(), 2);
}

/// The TUI shows a page as served, even one repeating message keys; a live
/// chunk merges into the last copy only.
#[test]
fn a_page_repeating_message_keys_is_shown_as_served() {
    let mut app = app();
    app.transcript_state.transcript_agent = Some("agent-a".into());
    let shown = || page(vec![say("agent-a", 1, "pi:e1", "attached 1")], None, None);
    let mut newest = shown();
    newest.transcript.entries.extend(shown().transcript.entries);
    newest.transcript.cursor = Some(cursor(2));
    newest.before = Some(TranscriptPosition {
        launch: 1,
        index: 1,
    });
    let older = newest.before;
    app.hydrated(None, newest);
    assert_eq!(texts(&app), ["\"attached 1\"", "\"attached 1\""]);
    app.hydrated(older, shown());
    assert_eq!(texts(&app), ["\"attached 1\""; 3]);
    app.event(say("agent-a", 3, "pi:e1", "+"));
    assert_eq!(
        texts(&app),
        ["\"attached 1\"", "\"attached 1\"", "\"attached 1+\""]
    );
}

#[test]
fn unavailable_history_is_visible_and_a_failed_page_reconnects_instead_of_stalling() {
    let mut app = app();
    app.transcript_state.transcript_agent = Some("agent-a".into());
    let mut missing = page(vec![], None, None);
    missing.unavailable_launches = vec![1, 2];
    app.hydrated(None, missing);
    assert!(app.status.contains("History unavailable") && app.status.contains("[1, 2]"));
    app.complete(Completion::Hydrated {
        id: "agent-a".into(),
        before: None,
        result: Err("connection closed".into()),
    });
    assert!(matches!(app.link_state.link, Link::Down(_)));
    assert!(app.status.contains("reconnecting"));
}

#[test]
fn rows_and_removals_are_pushed_and_a_lost_stream_resubscribes_from_the_cursor() {
    let mut app = app();
    let (tx, feed) = mpsc::sync_channel(16);
    app.link_state.feed = Some(feed);
    app.link_state.link = Link::Up;
    app.transcript_state.transcript_agent = Some("agent-a".into());
    app.transcript_state.hydration = Hydration::Ready(Some(cursor(7)));
    let mut busy = row("agent-b");
    busy.status = RunStatus::Thinking;
    tx.send(Feed::Note(Notification::Row(busy.clone())))
        .unwrap();
    tx.send(Feed::Note(Notification::Row(row("agent-c"))))
        .unwrap();
    app.dirty = false;
    app.drain_feed();
    assert!(app.dirty);
    assert_eq!(app.agents[1], busy);
    assert_eq!(app.agents.len(), 3);
    tx.send(Feed::Note(Notification::RowRemoved(
        demi_protocol::daemon::IdParams {
            id: "agent-a".into(),
        },
    )))
    .unwrap();
    app.drain_feed();
    assert_eq!(
        app.selected,
        Some("agent-b".into()),
        "selection moves off a removed agent"
    );
    // Back on agent-a's cursor for the resume check.
    app.selected = Some("agent-a".into());
    app.agents.insert(0, row("agent-a"));
    tx.send(Feed::Closed("demid closed the connection".into()))
        .unwrap();
    app.drain_feed();
    assert!(!app.link_state.connected && app.link_state.feed.is_none());
    assert!(matches!(app.link_state.link, Link::Down(_)));
    assert_eq!(app.since(), BTreeMap::from([("agent-a".into(), cursor(7))]));
    // Lagged resubscribes at once, still from the cursor.
    let (tx, feed) = mpsc::sync_channel(16);
    app.link_state.feed = Some(feed);
    app.link_state.link = Link::Up;
    tx.send(Feed::Note(Notification::Lagged)).unwrap();
    app.drain_feed();
    assert!(matches!(app.link_state.link, Link::Down(at) if at <= Instant::now()));
}

/// Pumps until `until` holds for the host events seen; no foreground may run.
fn pump_events(
    app: &mut App,
    worker: &Worker,
    rx: &Receiver<&'static str>,
    seen: &mut Vec<&'static str>,
    until: impl Fn(&[&'static str]) -> bool,
) {
    let end = Instant::now() + Duration::from_secs(5);
    while !until(seen) {
        assert!(app.pump(worker).is_none(), "foreground before ready");
        seen.extend(rx.try_iter());
        assert!(Instant::now() < end, "{seen:?}: {}", app.status);
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn pending_attach_keeps_pushes_flowing_lets_ctrl_c_interrupt_and_reports_the_outcome() {
    let (events, rx) = mpsc::channel();
    let (release, gate) = mpsc::channel();
    let (notes, feed) = mpsc::channel();
    let worker = Worker::start(FakeHost {
        events,
        subscribe_gate: None,
        snapshot_gate: None,
        send_gate: Some(gate),
        send_error: false,
        notes: Some(feed),
    })
    .unwrap();
    let mut app = app();
    app.start_action(HostAction::Attach("agent-a".into()));
    assert!(
        app.status
            .contains("waiting for agent-a's turn to settle — ctrl+c interrupts it"),
        "{}",
        app.status
    );
    let mut seen = Vec::new();
    pump_events(&mut app, &worker, &rx, &mut seen, |e| {
        e.contains(&"prepare")
    });
    // Pushed rows still apply while the attach waits on its own thread.
    pump_events(&mut app, &worker, &rx, &mut seen, |e| {
        e.contains(&"subscribe")
    });
    let mut busy = row("agent-b");
    busy.status = RunStatus::Thinking;
    notes.send(Notification::Row(busy.clone())).unwrap();
    let end = Instant::now() + Duration::from_secs(5);
    while app.agents[1] != busy {
        assert!(app.pump(&worker).is_none(), "foreground before ready");
        app.drain_feed();
        assert!(
            Instant::now() < end,
            "pushed row not applied: {}",
            app.status
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    app.key(ctrl('c'));
    assert!(app.mutation_pending, "{}", app.status);
    pump_events(&mut app, &worker, &rx, &mut seen, |e| {
        e.contains(&"interrupt")
    });
    pump_until(&mut app, &worker, |a| !a.mutation_pending);
    assert!(app.status.starts_with("Interrupt sent"), "{}", app.status);
    assert!(app.exit_notice().unwrap().contains("demi attach agent-a"));
    release.send(()).unwrap();
    let end = Instant::now() + Duration::from_secs(5);
    let foreground = loop {
        if let Some(foreground) = app.pump(&worker) {
            break foreground;
        }
        assert!(Instant::now() < end, "attach never became ready");
        std::thread::sleep(Duration::from_millis(1));
    };
    foreground.done.send((foreground.action)()).unwrap();
    pump_until(&mut app, &worker, |a| a.action.is_none());
    assert_eq!(app.status, "lease retained");
    seen.extend(rx.try_iter());
    assert!(seen.contains(&"foreground") && seen.contains(&"finish"));
    assert!(app.exit_notice().is_none());
}

#[test]
fn q_quits_while_attach_prepare_waits() {
    let (events, rx) = mpsc::channel();
    let (_release, gate) = mpsc::channel();
    let worker = Worker::start(FakeHost {
        events,
        subscribe_gate: None,
        snapshot_gate: None,
        send_gate: Some(gate),
        send_error: false,
        notes: None,
    })
    .unwrap();
    let mut app = app();
    app.start_action(HostAction::Attach("agent-a".into()));
    pump_until(&mut app, &worker, |a| {
        a.action.as_ref().is_some_and(|p| p.events.is_some())
    });
    assert!(rx.iter().any(|e| e == "prepare"));
    app.key(key('q'));
    assert!(app.quit);
    let notice = app.exit_notice().unwrap();
    assert!(notice.contains("releasing") && notice.contains("demi attach agent-a"));
    assert!(
        notice.contains("restarts first, it keeps waiting"),
        "{notice}"
    );
    assert!(
        !notice.contains("parked") && !notice.contains("demi resume"),
        "{notice}"
    );
}

fn agent(id: &str, lifecycle: Value, status: &str, extra: Value) -> AgentRow {
    let mut v = json!({"id":id,"name":id,"role":"worker","depth":0,"harness":"pi","cwd":"/tmp",
        "lifecycle":lifecycle,"status":status,"openRequests":0,"subagentsRunning":0});
    v.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    serde_json::from_value(v).unwrap()
}

fn usage(percent: f32, cost: f64) -> Value {
    json!({"usage":{"input":1,"output":1,"cacheRead":0,"cacheWrite":0,"costUsd":cost,"at":1,
        "context":{"window":200000,"percent":percent}}})
}

#[test]
fn tree_rows_preserve_names_selection_and_question_badges_under_metadata_pressure() {
    let running = json!({"state":"running"});
    let waiting = agent(
        "w3",
        running.clone(),
        "waiting_input",
        json!({"openRequests":1,"usage":usage(34.0, 1.23)["usage"].clone()}),
    );
    let mut app = App {
        agents: vec![row("w1"), row("w2"), waiting],
        selected: Some("w3".into()),
        link_state: LinkState {
            connected: true,
            ..LinkState::default()
        },
        ..App::default()
    };
    for width in [100, 92] {
        let text = screen(&mut app, width, 28);
        let (row_index, line) = text
            .lines()
            .enumerate()
            .find(|(_, line)| line.starts_with("│") && line.contains("w3"))
            .expect("waiting worker name should remain visible in its tree row");
        assert!(
            line.contains("34%") && line.contains("$1.23") && line.contains("?1"),
            "{width} columns: {line}"
        );
        let mut terminal = Terminal::new(TestBackend::new(width, 28)).unwrap();
        terminal.draw(|frame| app.draw(frame)).unwrap();
        let name_column = line[..line.find("w3").unwrap()].chars().count() as u16;
        assert!(
            terminal.backend().buffer()[(name_column, row_index as u16)]
                .modifier
                .contains(Modifier::REVERSED),
            "selected name must retain its highlight at {width} columns: {line}"
        );
    }

    let tool_agent = agent(
        "w2",
        running,
        "tool",
        json!({"openRequests":1,"usage":usage(34.0, 1.23)["usage"].clone()}),
    );
    app.agents = vec![row("w1"), tool_agent, row("w3")];
    app.selected = Some("w2".into());
    app.transcript_state.transcript = TranscriptView::new(vec![demi_render::model::Item {
        id: 0,
        rev: 0,
        body: demi_render::model::ItemBody::Tool(demi_render::model::Tool {
            name: "functions.web_search".into(),
            kind: demi_render::model::ToolKind::Mcp,
            params: String::new(),
            status: demi_render::model::ToolStatus::Running,
            output: vec![],
            summary: None,
        }),
    }]);
    for width in [100, 92] {
        let text = screen(&mut app, width, 28);
        let line = text
            .lines()
            .find(|line| line.starts_with("│") && line.contains("w2"))
            .unwrap();
        assert!(
            line.contains("?1") && line.contains("34%") && line.contains("$1.23"),
            "{width} columns: {line}"
        );
    }
}

#[test]
fn tree_rows_keep_common_prefix_names_distinguishable_before_optional_metadata() {
    let mut app = App {
        agents: ["backend-impl", "backend-tests"]
            .into_iter()
            .map(|name| {
                agent(
                    name,
                    json!({"state":"running"}),
                    "waiting_input",
                    json!({"depth":1,"openRequests":1,"usage":usage(38.0, 1.23)["usage"].clone()}),
                )
            })
            .collect(),
        selected: Some("backend-tests".into()),
        link_state: LinkState {
            connected: true,
            ..LinkState::default()
        },
        ..App::default()
    };
    for width in [92, 100, 120] {
        let text = screen(&mut app, width, 28);
        for name in ["backend-impl", "backend-tests"] {
            let line = text
                .lines()
                .find(|line| line.starts_with('│') && line.contains(name))
                .unwrap_or_else(|| panic!("{name} missing at {width} columns: {text}"));
            assert!(line.contains("?1"), "{width} columns: {line}");
        }
    }
}

#[test]
fn help_overlay_blocks_mouse_selection_and_transcript_scrolling() {
    let mut app = app();
    app.agents = vec![row("w1"), row("w2"), row("w3")];
    app.selected = Some("w2".into());
    screen(&mut app, 100, 28);
    app.popup.help = true;
    let tree = app.hit_rects.tree_rect;
    let transcript = app.hit_rects.transcript_inner;
    app.transcript_state.transcript.scroll = 4;

    app.mouse(
        MouseEventKind::Down(crossterm::event::MouseButton::Left),
        tree.x + 2,
        tree.y + 3,
    );
    app.mouse(
        MouseEventKind::ScrollDown,
        transcript.x + 1,
        transcript.y + 1,
    );

    assert_eq!(app.selected, Some("w2".into()));
    assert_eq!(app.focus, Focus::Tree);
    assert_eq!(app.transcript_state.transcript.scroll, 4);

    app.inbox.requests = vec![text_request("A", "agent-a")];
    app.open_inbox();
    let draft = app.inbox.inbox_editor.text();
    app.paste("hidden paste");
    assert_eq!(app.inbox.inbox_editor.text(), draft);
}

#[test]
fn selected_picker_marker_keeps_its_exact_glyph_and_space() {
    let app = App {
        popup: PopupState {
            picker: Some(Picker::new(
                "agent-a".into(),
                PickerKind::Thinking,
                ModelsResult {
                    thinking: Some("high".into()),
                    ..thinking_levels()
                },
                0,
            )),
            ..PopupState::default()
        },
        ..App::default()
    };
    let mut terminal = Terminal::new(TestBackend::new(60, 12)).unwrap();
    terminal
        .draw(|frame| app.draw_picker(frame, frame.area()))
        .unwrap();
    let selected = (0..12)
        .map(|y| {
            (0..60)
                .map(|x| terminal.backend().buffer()[(x, y)].symbol())
                .collect::<String>()
        })
        .find_map(|line| {
            let start = line.find("›")?;
            let end = start + "› high  ".len();
            Some(line[start..end].to_owned())
        })
        .unwrap();
    assert_eq!(selected, "› high  ");
}

#[test]
fn agent_status_glyphs_keep_their_exact_contextual_display() {
    let mut agent = row("agent-a");
    assert_eq!(status_glyph(&agent), "○");
    agent.status = RunStatus::Thinking;
    assert_eq!(status_glyph(&agent), "◐");
    agent.status = RunStatus::Retrying;
    assert_eq!(status_glyph(&agent), "…");
}

#[test]
fn tree_rows_show_activity_context_cost_and_questions_in_natural_order() {
    let running = json!({"state":"running"});
    let mut app = App {
        agents: vec![
            agent("w10", running.clone(), "idle", usage(12.0, 0.5)),
            agent(
                "w2",
                running.clone(),
                "waiting_input",
                json!({"openRequests":2}),
            ),
            agent("w1", running.clone(), "tool", usage(34.4, 1.234)),
            agent("w3", json!({"state":"parked"}), "idle", usage(80.0, 12.5)),
        ],
        selected: Some("w1".into()),
        link_state: LinkState {
            connected: true,
            ..LinkState::default()
        },
        ..App::default()
    };
    let names: Vec<_> = app
        .visible_agents()
        .iter()
        .map(|(row, _, _)| row.name.clone())
        .collect();
    assert_eq!(names, ["w1", "w2", "w3", "w10"]);
    let rows = |app: &mut App| -> Vec<String> {
        screen(app, 100, 10)
            .lines()
            .skip(1)
            .take(4)
            .map(|l| l.chars().take(33).collect::<String>())
            .collect()
    };
    let text = rows(&mut app);
    assert!(
        text[0].contains("w1") && text[0].contains("⚙ tool 34% $1.23"),
        "{text:?}"
    );
    assert!(text[1].contains("? waiting input ?2"), "{text:?}");
    assert!(text[2].contains("○ parked 80% $12"), "{text:?}");
    assert!(text[3].contains("○ idle 12% $0.50"), "{text:?}");
    assert!(!text.iter().any(|l| l.contains("running")), "{text:?}");
    // The focused agent's running tool replaces the bare "tool".
    app.transcript_state.transcript = TranscriptView::new(vec![demi_render::model::Item {
        id: 0,
        rev: 0,
        body: demi_render::model::ItemBody::Tool(demi_render::model::Tool {
            name: "bash".into(),
            kind: demi_render::model::ToolKind::Execute,
            params: "cargo test".into(),
            status: demi_render::model::ToolStatus::Running,
            output: vec![],
            summary: None,
        }),
    }]);
    assert!(rows(&mut app)[0].contains("⚙ bash 34%"));
    assert_eq!(natural_cmp("a02b", "a2c"), std::cmp::Ordering::Less);
    assert_eq!(natural_cmp("w9", "w10"), std::cmp::Ordering::Less);
}

fn opened(r: InteractionRequest, seq: u64) -> Notification {
    Notification::Event(EventEnvelope {
        agent_id: r.agent_id.clone(),
        cursor: cursor(seq),
        at: demi_protocol::ids::Timestamp(seq),
        event: AgentEvent::InteractionOpen(r),
    })
}
fn closed(id: &str, seq: u64) -> Notification {
    serde_json::from_value(json!({"method":"event","params":{"agentId":"agent-b",
        "cursor":cursor(seq),"at":seq,"event":{"type":"interaction_close",
        "data":{"request_id":id,"outcome":"answered"}}}}))
    .unwrap()
}

#[test]
fn a_new_open_question_rings_once() {
    let mut app = app();
    let (tx, feed) = mpsc::sync_channel(16);
    app.link_state.feed = Some(feed);
    // Pushes before the first list don't ring, nor do questions already
    // open when the TUI starts.
    tx.send(Feed::Note(opened(text_request("A", "agent-a"), 1)))
        .unwrap();
    app.drain_feed();
    app.apply_snapshot(Ok(Snapshot {
        agents: vec![row("agent-a"), row("agent-b")],
        requests: vec![text_request("A", "agent-a")],
        ..Snapshot::default()
    }));
    assert!(!std::mem::take(&mut app.inbox.bell));
    assert_eq!(app.inbox.requests.len(), 1);
    tx.send(Feed::Note(opened(text_request("A", "agent-a"), 2)))
        .unwrap();
    app.drain_feed();
    assert!(!std::mem::take(&mut app.inbox.bell));
    assert_eq!(app.inbox.requests.len(), 1, "no duplicate");
    tx.send(Feed::Note(opened(text_request("B", "agent-b"), 3)))
        .unwrap();
    app.drain_feed();
    assert!(std::mem::take(&mut app.inbox.bell));
    assert_eq!(app.inbox.requests.len(), 2);
    tx.send(Feed::Note(closed("B", 4))).unwrap();
    app.drain_feed();
    assert_eq!(app.inbox.requests.len(), 1);
    // Opened and closed within one batch (a replay): no ring.
    tx.send(Feed::Note(opened(text_request("C", "agent-b"), 5)))
        .unwrap();
    tx.send(Feed::Note(closed("C", 6))).unwrap();
    app.drain_feed();
    assert!(!std::mem::take(&mut app.inbox.bell));
    assert_eq!(app.inbox.requests.len(), 1);
}

#[test]
fn footer_omits_the_active_pane_name() {
    let mut app = app();
    for focus in [Focus::Tree, Focus::Transcript, Focus::Input, Focus::Inbox] {
        app.focus = focus;
        let text = screen(&mut app, 100, 30);
        let footer = text.lines().last().expect("footer");
        for pane in ["TREE", "TRANSCRIPT", "INPUT", "INBOX"] {
            assert!(
                !footer.contains(pane),
                "{focus:?} footer contains {pane}: {footer}"
            );
        }
    }
}

#[test]
fn help_is_an_overlay_and_the_footer_offers_q_only_where_it_quits() {
    let mut app = app();
    let text = screen(&mut app, 100, 30);
    assert!(
        text.lines().last().unwrap().contains("? help · q quit"),
        "{text}"
    );
    app.key(code(CrosstermKeyCode::Tab));
    let text = screen(&mut app, 100, 30);
    assert!(!text.lines().last().unwrap().contains("q quit"), "{text}");
    app.key(key('?'));
    let text = screen(&mut app, 100, 32);
    for want in [
        "Keys",
        "ctrl+c",
        "alt+enter",
        "needing input",
        "Inbox",
        "alt+←/→",
        "space a",
        "space ctrl+r",
    ] {
        assert!(text.contains(want), "{want}: {text}");
    }
    // Pane-local keys are swallowed until the overlay closes.
    app.key(key('i'));
    assert!(app.popup.help && app.focus == Focus::Transcript);
    app.key(code(CrosstermKeyCode::Esc));
    assert!(!app.popup.help);
    app.key(key(' '));
    app.key(key('?'));
    assert!(app.popup.help);
    app.key(key('q'));
    assert!(!app.popup.help && !app.quit);
    // The input box keeps `?` as text.
    app.key(key('i'));
    app.key(key('?'));
    assert!(!app.popup.help && app.editor.text().ends_with('?'));
    let text = screen(&mut app, 100, 30);
    assert!(
        !text.lines().last().unwrap().ends_with("· ? help"),
        "{text}"
    );
    app.focus = Focus::Inbox;
    app.key(key('?'));
    assert!(app.popup.help);
}

#[test]
fn thinking_gray_reaches_terminal_cells_and_avoids_the_themed_ansi_slot() {
    use demi_render::model::{Item, ItemBody};

    for expanded in [false, true] {
        for focused in [false, true] {
            let mut app = App {
                transcript_state: TranscriptState {
                    transcript: TranscriptView::new(vec![Item {
                        id: 0,
                        rev: 0,
                        body: ItemBody::Thinking {
                            text: "A long **plan** with `code`".into(),
                        },
                    }]),
                    ..TranscriptState::default()
                },
                ..App::default()
            };
            if expanded {
                app.transcript_state.transcript.expanded.insert(0);
            }
            app.transcript_state.transcript.focused = focused.then_some(0);
            let mut terminal = Terminal::new(TestBackend::new(12, 10)).unwrap();
            terminal
                .draw(|frame| app.draw_transcript(frame, frame.area()))
                .unwrap();
            let buffer = terminal.backend().buffer();
            // Collapsed, the clipped gist ends in an ellipsis; expanded, the
            // body wraps instead.
            if !expanded {
                assert!(buffer.content().iter().any(|cell| cell.symbol() == "…"));
            }
            for cell in buffer
                .content()
                .iter()
                .filter(|cell| !cell.symbol().trim().is_empty())
            {
                assert_eq!(cell.fg, Color::Indexed(248), "{cell:?}");
                assert_eq!(cell.bg, Color::Reset, "{cell:?}");
                for modifier in [Modifier::DIM, Modifier::ITALIC] {
                    assert!(cell.modifier.contains(modifier), "{cell:?}");
                }
            }
            // The gutter column, then the two-column block indent.
            let first = &buffer[(3, 0)];
            assert_eq!(first.modifier.contains(Modifier::REVERSED), focused);
            assert!(!buffer[(1, 0)].modifier.contains(Modifier::REVERSED));
            // Exercise the production backend too, without accessing a real terminal.
            let mut ansi = Vec::new();
            CrosstermBackend::new(&mut ansi)
                .draw(std::iter::once((0, 0, first)))
                .unwrap();
            let ansi = String::from_utf8(ansi).unwrap();
            assert!(ansi.contains("\x1b[38;5;248;49m"), "{ansi:?}");
            assert!(!ansi.contains("\x1b[38;5;7;"), "{ansi:?}");
            assert!(
                ansi.contains("\x1b[2m") && ansi.contains("\x1b[3m"),
                "{ansi:?}"
            );
        }
    }
}

/// A light-terminal check: the whole screen, with every kind of transcript
/// row and the tree, keeps the terminal's own background. Set
/// `DEMI_SCREEN_DUMP=1` to print it.
#[test]
fn full_screen_uses_the_terminal_background_and_palette() {
    use demi_render::model::{Item, ItemBody, Tool, ToolKind, ToolOut, ToolStatus};
    let tool = |name: &str, kind, params: &str, status, output| {
        ItemBody::Tool(Tool {
            name: name.into(),
            kind,
            params: params.into(),
            status,
            output,
            summary: None,
        })
    };
    let old = "fn range(n: u32) -> Vec<u32> {\n    (0..=n).collect()\n}\n";
    let bodies = vec![
        ItemBody::User("Fix the off-by-one in range() and run the tests.".into()),
        ItemBody::Thinking {
            text: "The user mentions an off-by-one. Read the file, then fix the bound.".into(),
        },
        ItemBody::Assistant("Let me look at `src/range.rs` first.".into()),
        tool(
            "read",
            ToolKind::Read,
            "src/range.rs",
            ToolStatus::Done,
            vec![ToolOut::Text(old.into())],
        ),
        tool(
            "edit",
            ToolKind::Edit,
            "src/range.rs",
            ToolStatus::Done,
            vec![ToolOut::Diff {
                path: "src/range.rs".into(),
                old: Some(old.into()),
                new: old.replace("0..=n", "0..n"),
            }],
        ),
        tool(
            "bash",
            ToolKind::Execute,
            "cargo test",
            ToolStatus::Failed,
            vec![ToolOut::Terminal {
                text: "error[E0308]: mismatched types".into(),
                exit_code: Some(101),
            }],
        ),
        tool(
            "bash",
            ToolKind::Execute,
            "cargo test",
            ToolStatus::Running,
            vec![],
        ),
        ItemBody::Assistant("Fixed the **bound**; the build is running again.".into()),
    ];
    let running = json!({"state":"running"});
    let mut app = App {
        agents: vec![
            agent("director", running.clone(), "thinking", usage(41.0, 0.82)),
            agent("w2", running.clone(), "tool", usage(34.0, 0.31)),
            agent(
                "w10",
                running.clone(),
                "waiting_input",
                json!({"openRequests":1}),
            ),
            agent("w3", json!({"state":"parked"}), "idle", usage(12.0, 0.05)),
        ],
        selected: Some("w2".into()),
        link_state: LinkState {
            connected: true,
            ..LinkState::default()
        },
        transcript_state: TranscriptState {
            transcript: TranscriptView::new(
                bodies
                    .into_iter()
                    .enumerate()
                    .map(|(i, body)| Item {
                        id: i as u64,
                        rev: 0,
                        body,
                    })
                    .collect(),
            ),
            ..TranscriptState::default()
        },
        ..App::default()
    };
    app.transcript_state.transcript.expanded.insert(4);
    app.transcript_state.transcript.focused = Some(5);
    app.set_status("Connected".into());
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    terminal.draw(|f| app.draw(f)).unwrap();
    let buffer = terminal.backend().buffer();
    let text = screen(&mut app, 100, 30);
    if std::env::var_os("DEMI_SCREEN_DUMP").is_some() {
        println!("{text}");
    }
    for want in [
        "Fix the off-by-one",
        "The user mentions",
        "edit ✓ src/range.rs  +1 -1",
        "- ",
        "+ ",
        "w2",
        "⚙ bash 34% $0.31",
    ] {
        assert!(text.contains(want), "{want}: {text}");
    }
    for cell in buffer.content() {
        assert_eq!(cell.bg, Color::Reset, "background on {:?}", cell.symbol());
        assert!(
            !matches!(cell.fg, Color::Rgb(..)),
            "RGB on {:?}",
            cell.symbol()
        );
    }
}

/// A director's mail collapses to one row, and its screen keeps the terminal's
/// background like a worker's.
#[test]
fn a_directors_mail_collapses_and_its_screen_keeps_the_terminal_background() {
    use demi_protocol::acp::{ContentBlock, ContentChunk, SessionUpdate, TextContent};
    use demi_protocol::event::TranscriptEntry;
    use demi_protocol::ids::Timestamp;
    use demi_render::acp;
    let chunk = |s: &str| ContentChunk::new(ContentBlock::Text(TextContent::new(s)));
    let entries = [
        SessionUpdate::UserMessageChunk(chunk("Fix the flaky tests.")),
        SessionUpdate::AgentMessageChunk(chunk("Dispatching **flaky** now.")),
        SessionUpdate::UserMessageChunk(chunk(
            "<agent-result id=\"01JW\" name=\"flaky\" turn=\"3\" status=\"done\">\n## Report\n\nFixed the race.\n</agent-result>",
        )),
        SessionUpdate::AgentMessageChunk(chunk("flaky fixed the race.")),
    ];
    let items = entries
        .into_iter()
        .enumerate()
        .map(|(i, update)| {
            acp::item(
                i as u64,
                0,
                &TranscriptEntry {
                    at: Timestamp(1),
                    update,
                },
            )
        })
        .collect();
    let running = json!({"state":"running"});
    let mut app = App {
        agents: vec![
            agent(
                "director",
                running.clone(),
                "idle",
                json!({"role":"director"}),
            ),
            agent("w2", running, "idle", json!({})),
        ],
        selected: Some("director".into()),
        transcript_state: TranscriptState {
            transcript_agent: Some("director".into()),
            transcript: TranscriptView::new(items),
            ..TranscriptState::default()
        },
        link_state: LinkState {
            connected: true,
            ..LinkState::default()
        },
        ..App::default()
    };
    let width = 100;
    let mut terminal = Terminal::new(TestBackend::new(width, 20)).unwrap();
    terminal.draw(|f| app.draw(f)).unwrap();
    let text = screen(&mut app, width, 20);
    let rows: Vec<&str> = text.lines().collect();
    let row = |needle: &str| rows.iter().position(|r| r.contains(needle)).unwrap();
    let mail = row("  flaky · done · turn 3 — Report");
    assert!(!text.contains("Fixed the race"), "{text}");
    assert!(
        row("Dispatching") < mail && mail < row("flaky fixed"),
        "{text}"
    );
    for cell in terminal.backend().buffer().content() {
        assert_eq!(cell.bg, Color::Reset, "background on {:?}", cell.symbol());
    }
}

#[test]
fn stopped_agents_show_user_facing_reason_labels_in_the_tree() {
    use demi_protocol::agent::StopReason;
    use demi_protocol::ids::Timestamp;

    for (reason, expected) in [
        (StopReason::User, "stopped"),
        (StopReason::RateLimited { resets_at: None }, "rate-limited"),
        (
            StopReason::RateLimited {
                resets_at: Some(Timestamp(1_800_000_000_000)),
            },
            "rate-limited",
        ),
    ] {
        let lifecycle = Lifecycle::Stopped(reason);
        assert_eq!(lifecycle_name(&lifecycle), expected);
        let mut stopped = agent(
            "w1",
            serde_json::to_value(&lifecycle).unwrap(),
            "idle",
            usage(34.0, 1.23),
        );
        if expected == "rate-limited" {
            stopped.status = RunStatus::RateLimited;
        }
        let before = serde_json::to_value(&stopped).unwrap();
        let mut app = App {
            agents: vec![stopped],
            selected: Some("w1".into()),
            link_state: LinkState {
                connected: true,
                ..LinkState::default()
            },
            ..App::default()
        };
        for width in [40, 160] {
            let text = screen(&mut app, width, 28);
            let tree = text
                .lines()
                .find(|line| line.starts_with('│') && line.contains("w1"))
                .expect("stopped agent's tree row");
            assert!(tree.contains(expected), "{width} columns: {tree}");
            assert!(
                tree.contains("34%") && tree.contains("$1.23"),
                "{width} columns: {tree}"
            );
            for debug in ["stopped:", "ratelimited", "resets_at", "timestamp("] {
                assert!(!text.contains(debug), "{width} columns: {text}");
            }
        }
        assert_eq!(serde_json::to_value(&app.agents[0]).unwrap(), before);
    }
}

#[test]
fn rate_limited_no_op_stop_messages_do_not_leak_reset_metadata() {
    use demi_protocol::agent::StopReason;
    use demi_protocol::ids::Timestamp;

    for resets_at in [None, Some(Timestamp(1_800_000_000_000))] {
        let lifecycle = Lifecycle::Stopped(StopReason::RateLimited { resets_at });
        // Both the unchanged-state and unexpected-result paths use the label.
        for (mode, verb, before) in [
            (StopMode::Park, "Park", lifecycle.clone()),
            (StopMode::Kill, "Kill", lifecycle.clone()),
            (StopMode::Park, "Park", Lifecycle::Running),
        ] {
            let mut app = app();
            app.mutation_pending = true;
            app.complete(Completion::Stopped {
                id: "agent-a".into(),
                mode,
                before: Some(before),
                result: Ok(lifecycle.clone()),
            });
            assert_eq!(
                app.status,
                format!("{verb} agent-a changed nothing: it is rate-limited")
            );
            assert!(!app.mutation_pending);
        }
    }
}

#[test]
fn stop_completion_distinguishes_transitions_from_noops_and_refusals() {
    for (mode, before, result, expected) in [
        (
            StopMode::Park,
            Some(Lifecycle::Running),
            Ok(Lifecycle::Parked { auto: None }),
            "Parked agent-a",
        ),
        (
            StopMode::Park,
            Some(Lifecycle::Parked { auto: None }),
            Ok(Lifecycle::Parked { auto: None }),
            "Park agent-a changed nothing: it is parked",
        ),
        (
            StopMode::Kill,
            Some(Lifecycle::Running),
            Ok(Lifecycle::Stopped(StopReason::User)),
            "Killed agent-a",
        ),
        (
            StopMode::Kill,
            Some(Lifecycle::Stopped(StopReason::User)),
            Ok(Lifecycle::Stopped(StopReason::User)),
            "Kill agent-a changed nothing: it is stopped",
        ),
        (
            StopMode::Park,
            None,
            Ok(Lifecycle::Parked { auto: None }),
            "Parked agent-a",
        ),
        (
            StopMode::Kill,
            None,
            Ok(Lifecycle::Stopped(StopReason::User)),
            "Killed agent-a",
        ),
        (
            StopMode::Kill,
            Some(Lifecycle::Running),
            Ok(Lifecycle::Exited),
            "Kill agent-a changed nothing: it is exited",
        ),
        (
            StopMode::Park,
            Some(Lifecycle::Running),
            Err("the agent is stopping".into()),
            "Park agent-a refused: the agent is stopping",
        ),
    ] {
        let mut app = app();
        app.mutation_pending = true;
        app.dirty = false;
        app.complete(Completion::Stopped {
            id: "agent-a".into(),
            mode,
            before,
            result,
        });
        assert_eq!(app.status, expected);
        assert!(!app.mutation_pending);
        assert!(app.dirty);
    }
}

#[test]
fn lifecycle_keys_confirm_kill_park_and_report_resume_all() {
    let (events, rx) = mpsc::channel();
    let worker = Worker::start(FakeHost {
        events,
        subscribe_gate: None,
        snapshot_gate: None,
        send_gate: None,
        send_error: false,
        notes: None,
    })
    .unwrap();
    let mut app = app();
    app.key(key(' '));
    app.key(key('x'));
    assert!(app.status.starts_with("Kill agent-a? "), "{}", app.status);
    assert!(screen(&mut app, 120, 10).contains("y confirms"));
    app.key(key('n'));
    assert_eq!(app.status, "Kill agent-a cancelled");
    assert!(!app.mutation_pending && app.pending.is_none());

    // ctrl+c, a click and a paste each cancel; ctrl+c does not interrupt.
    let arm = |app: &mut App| {
        app.key(key(' '));
        app.key(key('x'));
        assert!(app.kill_armed());
    };
    arm(&mut app);
    app.key(ctrl('c'));
    assert_eq!(app.status, "Kill agent-a cancelled");
    assert!(app.pending.is_none());
    arm(&mut app);
    app.mouse(MouseEventKind::ScrollDown, 0, 0);
    assert_eq!(app.status, "Kill agent-a cancelled");
    arm(&mut app);
    app.paste("y");
    assert_eq!(app.status, "Kill agent-a cancelled");
    // Another message replaced the prompt: a later y is not a kill.
    arm(&mut app);
    app.set_status("Connected".into());
    app.key(key('y'));
    assert!(!app.kill_armed() && app.pending.is_none());

    app.key(key(' '));
    app.key(key('x'));
    app.key(key('y'));
    pump_until(&mut app, &worker, |a| a.status == "Killed agent-a");
    app.agents[0].lifecycle = Lifecycle::Stopped(demi_protocol::agent::StopReason::User);
    app.key(key(' '));
    app.key(key('x'));
    app.key(key('y'));
    pump_until(&mut app, &worker, |a| !a.mutation_pending);
    assert_eq!(app.status, "Kill agent-a changed nothing: it is stopped");
    app.agents[0].lifecycle = Lifecycle::Running;
    app.mutation_pending = true;
    app.key(key(' '));
    app.key(key('s'));
    assert_eq!(app.status, "Another action is in progress; try again");
    app.mutation_pending = false;
    app.key(key(' '));
    app.key(key('s'));
    assert_eq!(app.status, "Parking agent-a…");
    pump_until(&mut app, &worker, |a| a.status == "Parked agent-a");
    assert_eq!(rx.try_iter().filter(|e| *e == "stop").count(), 3);
    assert!(!rx.try_iter().any(|e| e == "interrupt"));

    let interrupted = |id: &str, at: u64| {
        let mut r = row(id);
        r.lifecycle = Lifecycle::Interrupted { reason: None };
        r.last_activity = serde_json::from_value(json!({"at": at, "summary": "x"})).unwrap();
        r
    };
    let mut director = interrupted("agent-d", 0);
    director.role = Role::Director;
    app.agents = vec![
        interrupted("agent-a", 1),
        interrupted("agent-b", 5),
        row("agent-c"),
        director,
    ];
    let order: Vec<String> = resume_all_order(&app.agents)
        .into_iter()
        .map(|id| id.0)
        .collect();
    assert_eq!(order, ["agent-d", "agent-b", "agent-a"]);
    app.key(key(' '));
    app.key(ctrl('r'));
    assert_eq!(app.status, "Resuming 3 interrupted agent(s)…");
    pump_until(&mut app, &worker, |a| !a.mutation_pending);
    assert_eq!(
        app.status,
        "Resumed 2 of 3 interrupted agents; refused: agent-b: the agent is running"
    );

    app.agents = vec![row("agent-a")];
    app.key(key(' '));
    app.key(ctrl('r'));
    assert_eq!(app.status, "No interrupted agents to resume");
    assert!(app.pending.is_none());
}

#[test]
fn a_failed_agent_reads_failed_with_its_reason_not_starting() {
    // Rows from before the fix still carry the initial `starting` status.
    let failed = agent(
        "bad",
        json!({"state":"failed","message":"workspace: bad base revision: nosuchrev\nmore"}),
        "starting",
        json!({}),
    );
    let mut app = App {
        agents: vec![failed],
        selected: Some("bad".into()),
        link_state: LinkState {
            connected: true,
            ..LinkState::default()
        },
        ..App::default()
    };
    let text = screen(&mut app, 140, 28);
    assert!(text.contains("failed: workspace: bad base"), "{text}");
    assert!(text.contains("failed · — · — · tokens —"), "{text}");
    assert!(!text.contains("starting"), "{text}");
}

fn commands(names: &[(&str, &str)]) -> Vec<AgentCommand> {
    names
        .iter()
        .map(|(name, action)| {
            serde_json::from_value(json!({"name":name,"description":format!("{name} help"),
                "source":"builtin","action":action}))
            .unwrap()
        })
        .collect()
}

fn slash_app() -> App {
    let mut app = app();
    app.popup.commands.insert(
        "agent-a".into(),
        commands(&[
            ("compact", "compact"),
            ("copy", "copy"),
            ("model", "model"),
            ("thinking", "thinking"),
        ]),
    );
    app.focus = Focus::Input;
    app
}

#[test]
fn agent_header_uses_arrows_compact_counts_and_bare_missing_values() {
    let mut app = app();
    app.agents[0].usage = serde_json::from_value(json!({
        "input":12345,"output":2000000,"cacheRead":500,"cacheWrite":0,
        "costUsd":1.23456,"at":1,"context":{"window":200000,"percent":36.4}
    }))
    .unwrap();
    let worker = header_stats(&app.agents[0]);
    assert!(
        worker == "idle · 36% · $1.2346 · ↓12.3k ↑2.0m · diff —",
        "{worker}"
    );
    assert!(!worker.contains("cache"), "{worker}");
    assert!(!worker.contains("ctx "), "{worker}");
    assert!(!worker.contains("cost "), "{worker}");

    app.agents[0].role = Role::Director;
    let director = header_stats(&app.agents[0]);
    assert!(
        director == "idle · 36% · $1.2346 · ↓12.3k ↑2.0m",
        "{director}"
    );
    assert!(!director.contains("cache"), "{director}");
    assert!(!director.contains("diff"), "{director}");

    app.agents[0].usage = serde_json::from_value(json!({
        "input":0,"output":0,"cacheRead":0,"cacheWrite":0,"at":1
    }))
    .unwrap();
    let missing_context_and_cost = header_stats(&app.agents[0]);
    assert!(
        missing_context_and_cost == "idle · — · — · ↓0 ↑0",
        "{missing_context_and_cost}"
    );
    assert!(
        !missing_context_and_cost.contains("ctx "),
        "{missing_context_and_cost}"
    );
    assert!(
        !missing_context_and_cost.contains("cost "),
        "{missing_context_and_cost}"
    );

    app.agents[0].usage = None;
    let missing_usage = header_stats(&app.agents[0]);
    assert!(
        missing_usage == "idle · — · — · tokens —",
        "{missing_usage}"
    );
    assert!(!missing_usage.contains("cache"), "{missing_usage}");
}

#[test]
fn agent_header_shows_the_thinking_level_without_a_label() {
    let mut agent = row("scout");
    agent.model = Some("openai-codex/gpt-6-luna".into());
    agent.thinking = Some("xhigh".into());
    agent.workspace_id = Some("workspace-id".into());
    agent.jj_workspace = Some("demi-scout".into());
    agent.cwd = "/tmp/project".into();
    for role in [Role::Worker, Role::Director] {
        agent.role = role;
        let first = &header_lines(&agent, 120)[0];
        assert!(
            first.contains("scout Pi · openai-codex/gpt-6-luna:xhigh"),
            "{first}"
        );
        assert!(!first.contains("thinking"), "{first}");
        assert_eq!(
            first.contains("ws:demi-scout@ · /tmp/project"),
            role == Role::Worker
        );
    }
    agent.thinking = None;
    assert!(header_lines(&agent, 120)[0].ends_with("gpt-6-luna"));
}

#[test]
fn agent_header_omits_cache_to_keep_diff_and_workspace_warnings_visible() {
    let mut agent = row("scout");
    agent.usage = serde_json::from_value(json!({
        "input":12345,"output":2000000,"cacheRead":9876543,"cacheWrite":123456789,
        "costUsd":1.23456,"at":1,"context":{"window":200000,"percent":36.4}
    }))
    .unwrap();
    agent.diffstat = Some(demi_protocol::agent::Diffstat {
        files: 2,
        added: 42,
        removed: 7,
    });
    agent.workspace_stale = true;
    agent.workspace_notice = Some("kept edits".into());
    // The old cache segment consumed the space now used by this entire diff.
    let compact = &header_lines(&agent, 60)[1];
    assert!(compact.contains("diff 2 files +42 -7"), "{compact}");
    let wide = &header_lines(&agent, 80)[1];
    assert!(
        wide.ends_with("diff 2 files +42 -7 · stale · kept edits"),
        "{wide}"
    );
    for line in [compact, wide] {
        assert!(
            !line.contains("hit") && !line.contains("r9.9m") && !line.contains("w123m"),
            "{line}"
        );
    }
    // Omitting the display does not remove the collected cache counters.
    let usage = agent.usage.as_ref().unwrap();
    assert_eq!((usage.cache_read, usage.cache_write), (9876543, 123456789));
    let mut terminal = Terminal::new(TestBackend::new(80, 2)).unwrap();
    terminal
        .draw(|frame| App::default().draw_agent_header(frame, frame.area(), &agent))
        .unwrap();
    let warning_start = wide[..wide.find("stale").unwrap()].chars().count();
    for (x, c) in wide.chars().enumerate() {
        if x >= warning_start && !c.is_whitespace() {
            let cell = &terminal.backend().buffer()[(x as u16, 1)];
            assert_eq!(cell.fg, Color::Yellow, "{cell:?}");
            assert!(!cell.modifier.contains(Modifier::DIM), "{cell:?}");
        }
    }
}

#[test]
fn director_header_omits_cwd_workspace_and_diff() {
    let mut app = app();
    app.agents[0].role = Role::Director;
    app.agents[0].cwd = "/home/owner/.local/share/demi/director".into();
    app.agents[0].model = Some("anthropic/claude-x".into());
    app.agents[0].thinking = Some("high".into());
    let rendered = screen(&mut app, 160, 30);
    assert!(rendered.contains("anthropic/claude-x:high"), "{rendered}");
    assert!(!rendered.contains("share/demi/director"), "{rendered}");
    assert!(!rendered.contains("diff"), "{rendered}");
    assert!(!rendered.contains("shared ·"), "{rendered}");

    app.agents[0].role = Role::Worker;
    let rendered = screen(&mut app, 160, 30);
    assert!(rendered.contains("share/demi/director"), "{rendered}");
    assert!(rendered.contains("diff —"), "{rendered}");
}

#[test]
fn typing_slash_lists_matching_commands_and_enter_runs_the_highlighted_one() {
    let mut app = slash_app();
    app.key(key('/'));
    let rendered = screen(&mut app, 120, 30);
    for name in ["/compact", "/copy", "/model", "/thinking"] {
        assert!(rendered.contains(name), "{name}: {rendered}");
    }
    app.key(key('c'));
    app.key(key('o'));
    let rendered = screen(&mut app, 120, 30);
    assert!(rendered.contains("/compact") && rendered.contains("/copy"));
    assert!(!rendered.contains("/model"), "{rendered}");

    app.key(code(CrosstermKeyCode::Down));
    app.key(code(CrosstermKeyCode::Tab));
    assert_eq!(app.editor.text(), "/copy");

    app.editor.set_text("/mo");
    app.editor_revision += 1;
    app.popup.slash_index = 0;
    app.key(code(CrosstermKeyCode::Enter));
    assert!(
        matches!(
            app.pending.take(),
            Some(Work::Models {
                kind: PickerKind::Model,
                cycle: false,
                ..
            })
        ),
        "enter completes /mo to /model and opens the picker"
    );
}

#[test]
fn space_after_model_or_thinking_opens_the_picker() {
    for (name, kind) in [
        ("model", PickerKind::Model),
        ("thinking", PickerKind::Thinking),
    ] {
        let mut app = slash_app();
        for c in format!("/{name} ").chars() {
            app.key(key(c));
        }
        let Some(Work::Models {
            kind: queued,
            revision,
            cycle: false,
            ..
        }) = app.pending.take()
        else {
            panic!("/{name} + space should load the picker");
        };
        assert_eq!(queued, kind);
        assert_eq!(
            revision,
            Some(app.editor_revision),
            "the draft clears once a choice applies"
        );
        assert_eq!(app.editor.text(), format!("/{name} "));
    }

    // A prompt-forwarding command takes arguments as usual.
    let mut app = slash_app();
    app.popup
        .commands
        .insert("agent-a".into(), commands(&[("review", "prompt")]));
    for c in "/review ".chars() {
        app.key(key(c));
    }
    assert!(app.pending.is_none());
    assert!(screen(&mut app, 120, 30).contains("/review"));
}

#[test]
fn shift_tab_cycles_to_the_next_thinking_level_without_touching_the_draft() {
    let mut app = app();
    app.editor.set_text("draft");
    // A real draft revision can reach any u64 value; None must not alias one.
    app.editor_revision = u64::MAX;
    for focus in [Focus::Tree, Focus::Input] {
        app.focus = focus;
        app.key(KeyEvent::new(
            CrosstermKeyCode::BackTab,
            KeyModifiers::SHIFT,
        ));
        assert!(matches!(
            app.pending.take(),
            Some(Work::Models {
                cycle: true,
                revision: None,
                ..
            })
        ));
        assert_eq!(app.focus, focus, "shift+tab no longer moves focus");
        app.mutation_pending = false;
    }

    let models: ModelsResult = serde_json::from_value(json!({"models":[],
        "thinkingLevels":["off","low","high"],"thinking":"high"}))
    .unwrap();
    // The Models completion releases the load before it queues Configure.
    app.mutation_pending = true;
    app.complete(Completion::Models {
        id: "agent-a".into(),
        kind: PickerKind::Thinking,
        revision: None,
        cycle: true,
        result: Ok(models),
    });
    assert!(app.popup.picker.is_none());
    let Some(Work::Configure {
        thinking,
        revision,
        model: None,
        ..
    }) = app.pending.take()
    else {
        panic!("cycling configures the next level");
    };
    assert_eq!(
        thinking.as_deref(),
        Some("off"),
        "wraps after the last level"
    );
    assert_eq!(revision, None);
    app.mutation_pending = false;
    app.complete(Completion::Configured {
        id: "agent-a".into(),
        revision: None,
        result: Ok(serde_json::from_value(json!({"thinking":"off"})).unwrap()),
    });
    assert_eq!(app.editor.text(), "draft");
    assert_eq!(app.editor_revision, u64::MAX);
}

#[test]
fn clicking_a_pane_focuses_it() {
    let mut app = app();
    screen(&mut app, 120, 30);
    let input = app.hit_rects.input_rect;
    app.mouse(
        MouseEventKind::Down(crossterm::event::MouseButton::Left),
        input.x + 2,
        input.y + 1,
    );
    assert_eq!(app.focus, Focus::Input);
    let transcript = app.hit_rects.transcript_inner;
    app.mouse(
        MouseEventKind::Down(crossterm::event::MouseButton::Left),
        transcript.x + 1,
        transcript.y + transcript.height - 1,
    );
    assert_eq!(app.focus, Focus::Transcript);
    let tree = app.hit_rects.tree_rect;
    app.mouse(
        MouseEventKind::Down(crossterm::event::MouseButton::Left),
        tree.x + 1,
        tree.y + tree.height - 2,
    );
    assert_eq!(
        app.focus,
        Focus::Tree,
        "an empty tree row still focuses the tree"
    );
}

fn thinking_levels() -> ModelsResult {
    serde_json::from_value(json!({"models":[],"thinkingLevels":["low","high"],"thinking":"low"}))
        .unwrap()
}

fn picker_models() -> ModelsResult {
    serde_json::from_value(json!({
        "models": [
            {"provider":"alpha","id":"shared","name":"Human Model","reasoning":true},
            {"provider":"beta","id":"shared","name":"Human Model","reasoning":true},
            {"provider":"gamma","id":"family/plain","reasoning":false}
        ],
        "currentModel":"beta/shared",
        "thinkingLevels":["off","low","high"],
        "thinking":"high"
    }))
    .unwrap()
}

fn open_picker(app: &mut App, name: &str, models: ModelsResult) -> u64 {
    for c in format!("/{name} ").chars() {
        app.key(key(c));
    }
    let Some(Work::Models {
        id,
        kind,
        revision: Some(revision),
        cycle: false,
    }) = app.pending.take()
    else {
        panic!("space opens the picker");
    };
    app.complete(Completion::Models {
        id,
        kind,
        revision: Some(revision),
        cycle: false,
        result: Ok(models),
    });
    revision
}

#[test]
fn model_picker_rows_payloads_and_switching_status_have_distinct_labels() {
    for (index, value, status) in [
        (0, "alpha/shared", "Human Model"),
        (1, "beta/shared", "Human Model"),
        (2, "gamma/family/plain", "family/plain"),
    ] {
        let mut app = slash_app();
        let revision = open_picker(&mut app, "model", picker_models());
        let picker = app.popup.picker.as_ref().unwrap();
        assert_eq!(picker.index, 1, "selects the current provider/id");
        assert_eq!(picker.options.len(), 3);
        let rendered = screen(&mut app, 120, 30);
        assert!(rendered.contains("Choose model"), "{rendered}");
        for label in [
            "alpha/shared  Human Model",
            "beta/shared  Human Model",
            "gamma/family/plain",
        ] {
            assert!(rendered.contains(label), "{rendered}");
        }
        app.popup.picker.as_mut().unwrap().index = index;
        app.key(code(CrosstermKeyCode::Enter));
        assert!(app.popup.picker.is_none());
        assert_eq!(
            app.status,
            format!("Switching model for agent-a to {status}…")
        );
        assert!(matches!(app.pending.take(), Some(Work::Configure {
            id, model: Some(model), thinking: None, revision: sent,
        }) if id == AgentId::from("agent-a") && model == value && sent == Some(revision)));
        assert_eq!(app.editor.text(), "/model ", "retained until confirmed");
    }
}

#[test]
fn picker_selection_defaults_to_first_option_for_missing_or_unknown_current() {
    for name in ["model", "thinking"] {
        for current in [None, Some("not-listed")] {
            let mut models = picker_models();
            models.current_model = current.map(str::to_owned);
            models.thinking = current.map(str::to_owned);
            let mut app = slash_app();
            open_picker(&mut app, name, models);
            assert_eq!(
                app.popup.picker.as_ref().unwrap().index,
                0,
                "{name}: {current:?}"
            );
        }
    }
}

#[test]
fn thinking_picker_materializes_levels_and_keeps_navigation_and_configure_payload() {
    let mut app = slash_app();
    let revision = open_picker(&mut app, "thinking", picker_models());
    let picker = app.popup.picker.as_ref().unwrap();
    assert_eq!(picker.index, 2);
    let options = picker
        .options
        .iter()
        .map(|option| {
            (
                option.value.as_str(),
                option.label.as_str(),
                option.detail.as_deref(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        options,
        vec![
            ("off", "off", None),
            ("low", "low", None),
            ("high", "high", None)
        ]
    );
    let rendered = screen(&mut app, 120, 30);
    assert!(rendered.contains("Choose thinking level"), "{rendered}");
    assert!(rendered.contains("› high  "), "{rendered}");
    assert!(!rendered.contains("Human Model"), "{rendered}");
    app.key(code(CrosstermKeyCode::Down));
    assert_eq!(app.popup.picker.as_ref().unwrap().index, 2);
    app.key(key('k'));
    app.key(code(CrosstermKeyCode::Up));
    app.key(code(CrosstermKeyCode::Up));
    assert_eq!(app.popup.picker.as_ref().unwrap().index, 0);
    app.key(key('j'));
    app.key(code(CrosstermKeyCode::Enter));
    assert_eq!(app.status, "Setting agent-a thinking to low…");
    assert!(matches!(app.pending.take(), Some(Work::Configure {
        id, model: None, thinking: Some(level), revision: sent,
    }) if id == AgentId::from("agent-a") && level == "low" && sent == Some(revision)));
}

#[test]
fn picker_refuses_its_empty_list_even_when_the_other_kind_has_options() {
    for (name, status) in [
        ("model", "No models are configured in Pi"),
        ("thinking", "No thinking levels are available"),
    ] {
        let mut models = picker_models();
        if name == "model" {
            models.models.clear();
        } else {
            models.thinking_levels.clear();
        }
        let mut app = slash_app();
        open_picker(&mut app, name, models);
        assert!(app.popup.picker.is_none());
        assert!(app.pending.is_none());
        assert!(!app.mutation_pending);
        assert_eq!(app.status, status);
        assert_eq!(app.editor.text(), format!("/{name} "));
    }
}

#[test]
fn escape_closes_each_picker_without_changing_the_draft_or_revision() {
    for name in ["model", "thinking"] {
        let mut app = slash_app();
        let revision = open_picker(&mut app, name, picker_models());
        app.key(code(CrosstermKeyCode::Esc));
        assert!(app.popup.picker.is_none());
        assert!(app.pending.is_none());
        assert_eq!(app.editor.text(), format!("/{name} "));
        assert_eq!(app.editor_revision, revision);
        assert_eq!(app.status, "Picker closed; draft retained");
    }
}

#[test]
fn picker_configure_completion_only_clears_an_unchanged_successful_draft() {
    for name in ["model", "thinking"] {
        for (changed, success) in [(false, true), (true, true), (false, false)] {
            let mut app = slash_app();
            let revision = open_picker(&mut app, name, picker_models());
            app.key(code(CrosstermKeyCode::Enter));
            app.pending.take();
            if changed {
                app.key(key('x'));
            }
            let draft = app.editor.text();
            app.complete(Completion::Configured {
                id: "agent-a".into(),
                revision: Some(revision),
                result: if success {
                    Ok(serde_json::from_value(json!({})).unwrap())
                } else {
                    Err("configure refused".into())
                },
            });
            assert_eq!(
                app.editor.text(),
                if success && !changed {
                    String::new()
                } else {
                    draft
                }
            );
        }
    }
}

#[test]
fn stale_picker_loads_do_not_open_over_an_edited_draft_or_another_agent() {
    for name in ["model", "thinking"] {
        for switch_agent in [false, true] {
            let mut app = slash_app();
            for c in format!("/{name} ").chars() {
                app.key(key(c));
            }
            let Some(Work::Models {
                id,
                kind,
                revision: Some(revision),
                cycle,
            }) = app.pending.take()
            else {
                panic!("picker load expected");
            };
            if switch_agent {
                app.selected = Some("agent-b".into());
                app.sync_editor_agent();
                // A matching numeric revision on another agent is not the same draft.
                app.editor_revision = revision;
            } else {
                app.key(key('x'));
            }
            let draft = app.editor.text();
            app.complete(Completion::Models {
                id,
                kind,
                revision: Some(revision),
                cycle,
                result: Ok(picker_models()),
            });
            assert!(app.popup.picker.is_none());
            assert!(app.pending.is_none());
            assert_eq!(app.editor.text(), draft);
        }
    }
}

#[test]
fn typing_thinking_with_an_argument_straight_through_applies_it() {
    // The picker load answers while the owner is still typing.
    let mut app = slash_app();
    for c in "/thinking ".chars() {
        app.key(key(c));
    }
    let Some(Work::Models { revision, .. }) = app.pending.take() else {
        panic!("space opens the picker");
    };
    for c in "high".chars() {
        app.key(key(c));
    }
    app.complete(Completion::Models {
        id: "agent-a".into(),
        kind: PickerKind::Thinking,
        revision,
        cycle: false,
        result: Ok(thinking_levels()),
    });
    assert!(
        app.popup.picker.is_none(),
        "a draft that moved on gets no picker"
    );
    app.key(code(CrosstermKeyCode::Enter));
    assert!(
        matches!(app.pending.take(), Some(Work::Configure { thinking: Some(t), .. }) if t == "high")
    );

    // Enter before the load answers: the command runs once it does.
    let mut app = slash_app();
    for c in "/thinking ".chars() {
        app.key(key(c));
    }
    let Some(Work::Models { revision, .. }) = app.pending.take() else {
        panic!("space opens the picker");
    };
    for c in "high".chars() {
        app.key(key(c));
    }
    app.key(code(CrosstermKeyCode::Enter));
    assert!(app.pending.is_none(), "one action at a time");
    app.complete(Completion::Models {
        id: "agent-a".into(),
        kind: PickerKind::Thinking,
        revision,
        cycle: false,
        result: Ok(thinking_levels()),
    });
    assert!(app.popup.picker.is_none());
    assert!(
        matches!(app.pending.take(), Some(Work::Configure { thinking: Some(t), .. }) if t == "high")
    );
}

#[test]
fn enter_prefers_the_exact_command_and_never_guesses_between_prefixes() {
    let mut app = slash_app();
    app.popup.commands.insert(
        "agent-a".into(),
        commands(&[
            ("copy-diff", "prompt"),
            ("commit", "prompt"),
            ("copy", "copy"),
        ]),
    );
    for c in "/copy".chars() {
        app.key(key(c));
    }
    app.key(code(CrosstermKeyCode::Enter));
    assert!(
        matches!(
            app.pending.take(),
            Some(Work::Control {
                action: AgentControl::CopyAssistantText,
                ..
            })
        ),
        "exact /copy wins over a dynamic /copy-diff listed first"
    );
    app.mutation_pending = false;

    app.editor.set_text("/co");
    app.editor_revision += 1;
    app.key(code(CrosstermKeyCode::Enter));
    assert!(app.pending.is_none(), "ambiguous prefix waits for a choice");
    assert_eq!(app.editor.text(), "/co");
    app.key(code(CrosstermKeyCode::Tab));
    assert_eq!(app.editor.text(), "/co", "no longer shared prefix than /co");
    app.key(key('p'));
    app.key(code(CrosstermKeyCode::Tab));
    assert_eq!(
        app.editor.text(),
        "/copy",
        "tab extends to the shared prefix"
    );

    app.editor.set_text("/");
    app.editor_revision += 1;
    app.popup.slash_index = 0;
    app.popup.slash_chosen = false;
    app.key(code(CrosstermKeyCode::Enter));
    assert!(
        app.pending.is_none(),
        "a bare / never runs the first command"
    );
    app.key(code(CrosstermKeyCode::Down));
    app.key(code(CrosstermKeyCode::Tab));
    assert_eq!(app.editor.text(), "/commit", "an explicit choice completes");
}

#[test]
fn slash_popup_steps_bounds_stale_indices_and_selection() {
    for (index, direction, expected) in [
        (0, CrosstermKeyCode::Up, 0),
        (0, CrosstermKeyCode::Down, 1),
        (3, CrosstermKeyCode::Down, 3),
        (3, CrosstermKeyCode::Up, 2),
        (99, CrosstermKeyCode::Up, 2),
        (99, CrosstermKeyCode::Down, 3),
    ] {
        let mut app = slash_app();
        app.editor.set_text("/");
        app.popup.slash_index = index;
        app.key(code(direction));
        assert_eq!(app.popup.slash_index, expected, "{index} {direction:?}");
        assert!(app.popup.slash_chosen);
        assert_eq!(app.editor.text(), "/");
    }

    let mut app = slash_app();
    app.editor.set_text("/no-match");
    app.popup.slash_index = 8;
    for direction in [CrosstermKeyCode::Up, CrosstermKeyCode::Down] {
        app.key(code(direction));
        assert_eq!(app.popup.slash_index, 8);
        assert!(!app.popup.slash_chosen);
    }

    let mut app = slash_app();
    app.editor.set_text("/co");
    app.key(KeyEvent::new(CrosstermKeyCode::Down, KeyModifiers::CONTROL));
    assert_eq!(app.popup.slash_index, 0);
    assert!(!app.popup.slash_chosen);
    app.key(KeyEvent::new(CrosstermKeyCode::Down, KeyModifiers::SHIFT));
    assert_eq!(app.popup.slash_index, 1);
    assert!(app.popup.slash_chosen);
    app.key(code(CrosstermKeyCode::Tab));
    assert_eq!(app.editor.text(), "/copy");
    assert_eq!(app.popup.slash_index, 0);
    assert!(!app.popup.slash_chosen);

    let mut app = slash_app();
    app.editor.set_text("/co");
    app.key(code(CrosstermKeyCode::Down));
    app.key(KeyEvent::new(CrosstermKeyCode::Enter, KeyModifiers::SHIFT));
    assert_eq!(app.editor.text(), "/co\n");
    assert!(app.pending.is_none());
    assert!(!app.popup.slash_chosen);
}

#[test]
fn popup_clicks_keep_typing_focus_and_inbox_is_not_modal() {
    let mut app = slash_app();
    app.key(key('/'));
    screen(&mut app, 120, 30);
    let (popup, start) = app.hit_rects.slash_popup.expect("popup drawn");
    assert_eq!(start, 0);
    app.mouse(
        MouseEventKind::Down(crossterm::event::MouseButton::Left),
        popup.x + 3,
        popup.y + 3,
    );
    assert_eq!(app.focus, Focus::Input, "a popup click keeps typing focus");
    assert_eq!(app.popup.slash_index, 2);
    app.key(code(CrosstermKeyCode::Tab));
    assert_eq!(app.editor.text(), "/model");

    app.inbox.requests = vec![text_request("q1", "agent-a")];
    app.open_inbox();
    assert_eq!(app.focus, Focus::Inbox);
    let input = app.hit_rects.input_rect;
    app.mouse(
        MouseEventKind::Down(crossterm::event::MouseButton::Left),
        input.x + 2,
        input.y + 1,
    );
    assert_eq!(
        app.focus,
        Focus::Input,
        "the visible input remains a peer pane"
    );
}

#[test]
fn tree_indents_by_drawn_nesting_not_dispatch_depth() {
    let mut app = app();
    let mut director = row("director");
    director.role = Role::Director;
    let mut child = row("child");
    child.parent_id = Some("director".into());
    child.depth = 1;
    let mut owners = row("owners-worker");
    owners.depth = 1; // dispatched by the owner: depth 1, no parent row
    app.agents = vec![director, child, owners];
    app.selected = Some("director".into());
    let rendered = screen(&mut app, 120, 20);
    let line = |name: &str| {
        rendered
            .lines()
            .filter(|l| l.starts_with('│'))
            .find_map(|l| l.find(name).map(|byte| l[..byte].chars().count()))
            .unwrap_or_else(|| panic!("{name}: {rendered}"))
    };
    // Name columns within the tree pane (its rows start with the border).
    let director = line("D director") + "D ".len();
    assert_eq!(line("owners-worker"), director, "{rendered}");
    assert!(line("child") > director, "{rendered}");
}

#[test]
fn up_recalls_messages_sent_to_this_agent_and_down_returns_to_empty() {
    let mut app = app();
    app.focus = Focus::Input;
    for text in ["first", "second"] {
        app.editor.set_text(text);
        app.editor_revision += 1;
        app.key(code(CrosstermKeyCode::Enter));
        assert!(matches!(app.pending.take(), Some(Work::Send { .. })));
        app.mutation_pending = false;
        app.editor.clear();
    }
    app.key(code(CrosstermKeyCode::Up));
    assert_eq!(app.editor.text(), "second");
    app.key(code(CrosstermKeyCode::Up));
    assert_eq!(app.editor.text(), "first");
    app.key(code(CrosstermKeyCode::Up));
    assert_eq!(app.editor.text(), "first", "stops at the oldest");
    app.key(code(CrosstermKeyCode::Down));
    assert_eq!(app.editor.text(), "second");
    app.key(code(CrosstermKeyCode::Down));
    assert_eq!(app.editor.text(), "", "down past the newest clears");

    // An edited draft keeps Up/Down for the editor; other agents have their own.
    app.editor.set_text("typing");
    app.key(code(CrosstermKeyCode::Up));
    assert_eq!(app.editor.text(), "typing");
    app.selected = Some("agent-b".into());
    app.key(code(CrosstermKeyCode::Up));
    assert_eq!(app.editor.text(), "", "agent-b has no history");
}

#[test]
fn secondary_text_uses_the_theme_foreground_not_ansi_dark_gray() {
    let mut app = app();
    app.set_status("status text".into());
    let mut terminal = Terminal::new(TestBackend::new(120, 20)).unwrap();
    terminal.draw(|f| app.draw(f)).unwrap();
    let buffer = terminal.backend().buffer();
    let footer = 19;
    let cell = &buffer[(2, footer)];
    assert_eq!(cell.symbol(), "s");
    assert_eq!(
        cell.fg,
        Color::Reset,
        "light themes render dark gray near-white"
    );
    assert!(cell.modifier.contains(Modifier::DIM));
}

#[test]
fn agent_layout_maps_header_widgets_input_and_focused_panes_to_their_rectangles() {
    let agent = || {
        serde_json::from_value(json!({"id":"agent-a","name":"agent-a","role":"worker",
            "depth":0,"harness":"pi","cwd":"/tmp","lifecycle":{"state":"running"},"status":"thinking",
            "openRequests":0,"subagentsRunning":0,
            "extensionStatus":{"status":"STATUS-AREA"},
            "widgets":[{"key":"above","lines":["ABOVE-AREA"],"placement":"above_editor"},
                       {"key":"below","lines":["BELOW-AREA"],"placement":"below_editor"}]}))
        .unwrap()
    };

    let mut normal = app();
    normal.agents[0] = agent();
    normal.focus = Focus::Transcript;
    let rendered = screen(&mut normal, 120, 30);
    assert_eq!(normal.hit_rects.tree_rect, Rect::new(0, 0, 40, 29));
    assert_eq!(normal.hit_rects.transcript_inner, Rect::new(41, 2, 78, 21));
    assert_eq!(normal.hit_rects.input_rect, Rect::new(40, 24, 80, 3));
    let rows: Vec<_> = rendered.lines().collect();
    assert!(
        rows[0]
            .chars()
            .skip(40)
            .collect::<String>()
            .contains("agent-a"),
        "agent header row: {}",
        rows[0]
    );
    assert!(rows[23].contains("ABOVE-AREA"), "above input: {}", rows[23]);
    assert!(
        rows[27].contains("STATUS-AREA"),
        "below input: {}",
        rows[27]
    );
    assert!(
        rows[28].contains("BELOW-AREA"),
        "lower widget: {}",
        rows[28]
    );

    let mut tree = app();
    tree.agents[0] = agent();
    tree.focus = Focus::Tree;
    let rendered = screen(&mut tree, 60, 30);
    assert_eq!(tree.hit_rects.tree_rect, Rect::new(0, 0, 60, 23));
    assert_eq!(tree.hit_rects.input_rect, Rect::new(0, 24, 60, 3));
    let rows: Vec<_> = rendered.lines().collect();
    assert!(rows[0].contains("Agents"), "tree header: {}", rows[0]);
    assert!(rows[23].contains("ABOVE-AREA"), "above input: {}", rows[23]);
    assert!(
        rows[27].contains("STATUS-AREA"),
        "below input: {}",
        rows[27]
    );
    assert!(
        rows[28].contains("BELOW-AREA"),
        "lower widget: {}",
        rows[28]
    );

    let mut inbox = app();
    inbox.agents[0] = agent();
    inbox.inbox.requests = vec![text_request("A", "agent-a")];
    inbox.open_inbox();
    let rendered = screen(&mut inbox, 60, 30);
    assert_eq!(inbox.hit_rects.input_rect, Rect::new(0, 24, 60, 3));
    assert_eq!(inbox.hit_rects.inbox_list_rect, Rect::new(1, 1, 58, 22));
    assert!(rendered.contains("Inbox"), "{rendered}");
    assert!(rendered.contains("question-A"), "{rendered}");
    assert!(
        !rendered.contains("ABOVE-AREA"),
        "inbox replaces widgets: {rendered}"
    );
    assert!(
        !rendered.contains("STATUS-AREA"),
        "inbox replaces widgets: {rendered}"
    );
}

#[test]
fn queue_widgets_and_extension_status_render_around_the_input_like_pi() {
    let mut app = app();
    app.agents[0] = serde_json::from_value(json!({"id":"agent-a","name":"agent-a","role":"worker",
        "depth":0,"harness":"pi","cwd":"/tmp","lifecycle":{"state":"running"},"status":"thinking",
        "openRequests":0,"subagentsRunning":0,
        "extensionStatus":{"mcp":"\u{1b}[32m2 servers\u{1b}[0m","todo":"3 open"},
        "widgets":[{"key":"plan","lines":["PLAN-ABOVE"],"placement":"above_editor"},
                   {"key":"tips","lines":["TIP-BELOW"],"placement":"below_editor"}],
        "queued":[{"text":"steer me\nsecond line","followUp":false,"origin":"human"},
                  {"text":"result text","followUp":true,"origin":"demi"},
                  {"text":"worker one","followUp":false,"origin":"agent"},
                  {"text":"worker two","followUp":false,"origin":"agent"}]}))
    .unwrap();
    let rendered = screen(&mut app, 120, 30);
    let row = |needle: &str| {
        rendered
            .lines()
            .position(|l| l.contains(needle))
            .unwrap_or_else(|| panic!("{needle}: {rendered}"))
    };
    assert!(row("PLAN-ABOVE") < row("Steering: steer me"));
    assert!(row("Steering: steer me") < row("Also queued: 2 from agents, 1 from Demi"));
    assert!(
        !rendered.contains("second line"),
        "one line per queued message"
    );
    assert!(
        !rendered.contains("worker one") && !rendered.contains("result text"),
        "messages others queued fold into a count: {rendered}"
    );
    assert!(row("alt+↑ to edit your queued messages") < row("TIP-BELOW"));
    assert!(
        row("2 servers · 3 open") < row("TIP-BELOW"),
        "status first: {rendered}"
    );
    assert!(!rendered.contains("[32m"), "escapes stripped: {rendered}");
}

#[test]
fn alt_up_takes_queued_messages_back_into_the_draft_without_interrupting() {
    let mut app = app();
    app.agents[0].queued = vec![
        serde_json::from_value(json!({"text":"one","followUp":true,"origin":"human"})).unwrap(),
    ];
    app.focus = Focus::Input;
    app.editor.set_text("typing");
    app.key(KeyEvent::new(CrosstermKeyCode::Up, KeyModifiers::ALT));
    assert!(
        matches!(app.pending.take(), Some(Work::Dequeue(id)) if id == AgentId::from("agent-a"))
    );
    app.complete(Completion::Dequeued {
        id: "agent-a".into(),
        result: Ok(vec!["one".into(), "two".into()]),
    });
    assert_eq!(app.editor.text(), "one\n\ntwo\n\ntyping");
    assert!(app.status.contains("2 queued message(s)"), "{}", app.status);

    app.focus = Focus::Tree;
    app.key(KeyEvent::new(CrosstermKeyCode::Up, KeyModifiers::ALT));
    assert!(
        matches!(app.pending.take(), Some(Work::Dequeue(_))),
        "works from the tree too"
    );
    app.complete(Completion::Dequeued {
        id: "agent-a".into(),
        result: Ok(vec![]),
    });
    assert!(
        app.status.contains("Nothing of yours is queued"),
        "{}",
        app.status
    );

    // Only Demi's pushes and agents' messages queued: no clear_queue round
    // trip that would just requeue them.
    app.agents[0].queued = vec![
        serde_json::from_value(json!({"text":"worker result","followUp":true,"origin":"demi"}))
            .unwrap(),
        serde_json::from_value(json!({"text":"capacity?","followUp":false,"origin":"agent"}))
            .unwrap(),
    ];
    app.set_status(String::new());
    app.key(KeyEvent::new(CrosstermKeyCode::Up, KeyModifiers::ALT));
    assert!(app.pending.is_none());
    assert!(
        app.status.contains("Nothing of yours is queued"),
        "{}",
        app.status
    );
}

#[test]
fn a_short_pane_keeps_the_input_and_the_status_line() {
    let mut app = app();
    app.agents[0] = serde_json::from_value(json!({"id":"agent-a","name":"agent-a","role":"worker",
        "depth":0,"harness":"pi","cwd":"/tmp","lifecycle":{"state":"running"},"status":"thinking",
        "openRequests":0,"subagentsRunning":0,"extensionStatus":{"mcp":"STATUS-LINE"},
        "widgets":[{"key":"big","lines":["W1","W2","W3","W4","W5","W6"],"placement":"above_editor"},
                   {"key":"low","lines":["L1","L2","L3","L4"],"placement":"below_editor"}],
        "queued":[{"text":"q1","followUp":true,"origin":"human"}]}))
    .unwrap();
    app.focus = Focus::Input;
    app.editor.set_text("DRAFT-TEXT");
    let rendered = screen(&mut app, 120, 14);
    assert!(
        rendered.contains("DRAFT-TEXT"),
        "the input keeps a content row: {rendered}"
    );
    assert!(rendered.contains("STATUS-LINE"), "{rendered}");
    assert!(
        app.hit_rects.input_rect.height >= 3,
        "{:?}",
        app.hit_rects.input_rect
    );
}

#[test]
fn extension_text_drops_terminal_escapes_and_controls() {
    assert_eq!(plain_text("\u{1b}[1;32mok\u{1b}[0m\tdone"), "ok done");
    assert_eq!(
        plain_text("\u{1b}]8;;http://x\u{7}link\u{1b}]8;;\u{1b}\\"),
        "link"
    );
    assert_eq!(plain_text("bell\u{7}"), "bell");
    assert_eq!(
        plain_text("\u{1b}(Bplain"),
        "plain",
        "tput sgr0's charset escape"
    );
}

/// An agent whose cwd is `root/repo` and whose `~` is `root/home`.
fn at_app(root: &std::path::Path) -> App {
    for dir in ["repo/src/a/b", "repo/docs", "repo/target", "home/notes"] {
        std::fs::create_dir_all(root.join(dir)).unwrap();
    }
    for file in [
        "repo/src/main.rs",
        "repo/src/app.rs",
        "repo/src/a/b/deepname.rs",
        "repo/docs/my notes.md",
        "repo/target/built",
        "home/notes/todo.md",
    ] {
        std::fs::write(root.join(file), "").unwrap();
    }
    std::fs::write(root.join("repo/.gitignore"), "target\n").unwrap();
    let mut app = app();
    app.agents[0].cwd = root.join("repo");
    app.popup.home = Some(root.join("home"));
    app.focus = Focus::Input;
    app
}

fn type_text(app: &mut App, text: &str) {
    for c in text.chars() {
        app.key(key(c));
    }
}

/// Let the `@` popup's listing arrive, as the event loop's pump would.
fn listed(app: &mut App) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        app.refresh_listings();
        if !app
            .popup
            .listings
            .values()
            .any(|l| matches!(l, Listing::Loading(_)))
        {
            return;
        }
        assert!(Instant::now() < deadline, "listing never arrived");
        std::thread::sleep(Duration::from_millis(5));
    }
}

// Seed a deterministic listing so navigation tests exercise actual popup routing.
fn path_navigation_app(root: &std::path::Path, paths: &[&str]) -> App {
    let mut app = at_app(root);
    app.editor.set_text("@");
    let (_, query) = app.at_query().unwrap();
    app.popup.listings.insert(
        query.source,
        Listing::Ready(
            paths
                .iter()
                .map(|path| Entry {
                    path: (*path).into(),
                })
                .collect(),
        ),
    );
    app
}

#[test]
fn path_popup_steps_bounds_stale_indices_and_selection() {
    let root = tempfile::tempdir().unwrap();
    for (index, direction, expected) in [
        (0, CrosstermKeyCode::Up, 0),
        (0, CrosstermKeyCode::Down, 1),
        (2, CrosstermKeyCode::Down, 2),
        (2, CrosstermKeyCode::Up, 1),
        (99, CrosstermKeyCode::Up, 1),
        (99, CrosstermKeyCode::Down, 2),
    ] {
        let mut app = path_navigation_app(root.path(), &["a", "b", "c"]);
        app.popup.slash_index = index;
        app.key(code(direction));
        assert_eq!(app.popup.slash_index, expected, "{index} {direction:?}");
        assert!(app.popup.slash_chosen);
        assert_eq!(app.editor.text(), "@");
    }

    let mut app = path_navigation_app(root.path(), &["a", "b", "c"]);
    app.key(code(CrosstermKeyCode::Enter));
    assert_eq!(app.status_kind, StatusKind::PathChoice);
    assert_eq!(app.editor.text(), "@");
    app.key(KeyEvent::new(CrosstermKeyCode::Down, KeyModifiers::CONTROL));
    assert_eq!(app.popup.slash_index, 0);
    assert!(!app.popup.slash_chosen);
    app.key(KeyEvent::new(CrosstermKeyCode::Down, KeyModifiers::SHIFT));
    assert_eq!(app.popup.slash_index, 1);
    assert!(app.popup.slash_chosen);
    app.key(code(CrosstermKeyCode::Enter));
    assert_eq!(app.editor.text(), "@b ");
    assert_eq!(app.popup.slash_index, 0);
    assert!(!app.popup.slash_chosen);
    assert!(app.pending.is_none());

    let mut app = path_navigation_app(root.path(), &["a", "b", "c"]);
    app.key(code(CrosstermKeyCode::Down));
    app.key(KeyEvent::new(CrosstermKeyCode::Enter, KeyModifiers::SHIFT));
    assert_eq!(app.editor.text(), "@\n");
    assert!(app.pending.is_none());
    assert!(!app.popup.slash_chosen);
}

#[test]
fn path_popup_empty_and_loading_keep_wait_escape_and_send_behavior() {
    let root = tempfile::tempdir().unwrap();
    for loading in [false, true] {
        let mut app = path_navigation_app(root.path(), &[]);
        if loading {
            app.popup.listings.clear();
        }
        app.popup.slash_index = 8;
        for direction in [CrosstermKeyCode::Up, CrosstermKeyCode::Down] {
            app.key(code(direction));
            assert_eq!(app.popup.slash_index, 8);
            assert!(!app.popup.slash_chosen);
        }
        app.key(KeyEvent::new(CrosstermKeyCode::Tab, KeyModifiers::SHIFT));
        assert_eq!(app.status_kind, StatusKind::PathWaiting);
        assert_eq!(app.editor.text(), "@");
        app.key(code(CrosstermKeyCode::Esc));
        assert!(app.at_query().is_none());
        assert!(app.editor.is_inserting());
        assert_eq!(app.editor.text(), "@");

        let mut app = path_navigation_app(root.path(), &[]);
        if loading {
            app.popup.listings.clear();
        }
        app.key(code(CrosstermKeyCode::Enter));
        assert!(matches!(app.pending, Some(Work::Send { ref text, .. }) if text == "@"));
    }
}

#[test]
fn at_lists_cwd_paths_and_tab_or_enter_inserts_the_match() {
    let root = tempfile::tempdir().unwrap();
    let mut app = at_app(root.path());
    type_text(&mut app, "see @");
    let rendered = screen(&mut app, 120, 30);
    assert!(rendered.contains("Listing files…"), "{rendered}");
    listed(&mut app);
    let rendered = screen(&mut app, 120, 30);
    assert!(rendered.contains(" Files ·"), "{rendered}");
    assert!(rendered.contains("src/main.rs"), "{rendered}");
    assert!(!rendered.contains("target"), "ignored: {rendered}");

    type_text(&mut app, "main");
    app.key(code(CrosstermKeyCode::Tab));
    assert_eq!(app.editor.text(), "see @src/main.rs ");
    listed(&mut app);
    assert!(!screen(&mut app, 120, 30).contains(" Files ·"));

    type_text(&mut app, "@app");
    listed(&mut app);
    app.key(code(CrosstermKeyCode::Enter));
    assert_eq!(app.editor.text(), "see @src/main.rs @src/app.rs ");
    assert!(app.pending.is_none(), "enter inserted rather than sent");

    type_text(&mut app, "@my no");
    // The space ended the token: no popup, no completion.
    assert!(app.at_query().is_none());
    app.editor.set_text("@\"my no");
    app.editor_revision += 1;
    listed(&mut app);
    app.key(code(CrosstermKeyCode::Enter));
    assert_eq!(app.editor.text(), "@\"docs/my notes.md\" ");
}

#[test]
fn path_popup_keeps_directories_cyan_and_files_uncolored_for_both_sources() {
    let root = tempfile::tempdir().unwrap();
    let mut app = at_app(root.path());
    for (query, prefix) in [("@", ""), ("@./", "./")] {
        app.editor.set_text(query);
        app.editor_revision += 1;
        listed(&mut app);
        let mut terminal = Terminal::new(TestBackend::new(120, 30)).unwrap();
        terminal.draw(|frame| app.draw(frame)).unwrap();
        let (popup, _) = app.hit_rects.slash_popup.expect("path popup drawn");
        let buffer = terminal.backend().buffer();
        for (name, expected) in [("docs/", Color::Cyan), (".gitignore", Color::Reset)] {
            let shown = format!("{prefix}{name}");
            let cell = (popup.y..popup.bottom())
                .find_map(|y| {
                    let row: String = (popup.x..popup.right())
                        .map(|x| buffer[(x, y)].symbol())
                        .collect();
                    row.find(&shown)
                        .map(|offset| &buffer[(popup.x + u16::try_from(offset).unwrap(), y)])
                })
                .unwrap_or_else(|| panic!("{shown} missing from {query} popup"));
            assert_eq!(cell.fg, expected, "{query}: {shown}");
        }
    }
}

#[test]
fn the_director_completes_from_the_launch_directory_with_anchored_paths() {
    let root = tempfile::tempdir().unwrap();
    let mut app = at_app(root.path());
    let private = root.path().join("director");
    std::fs::create_dir_all(&private).unwrap();
    app.agents[0].role = Role::Director;
    app.agents[0].cwd = private;
    app.popup.launch_dir = Some(root.path().join("repo"));
    app.popup.home = Some(root.path().to_path_buf());

    type_text(&mut app, "@main");
    listed(&mut app);
    app.key(code(CrosstermKeyCode::Tab));
    assert_eq!(app.editor.text(), "@~/repo/src/main.rs ");

    // A path already anchored at home is inserted as typed.
    type_text(&mut app, "@~/home/notes/to");
    listed(&mut app);
    app.key(code(CrosstermKeyCode::Tab));
    assert_eq!(
        app.editor.text(),
        "@~/repo/src/main.rs @~/home/notes/todo.md "
    );

    // Outside home the launch directory is written absolute.
    app.popup.home = Some(root.path().join("home"));
    app.editor.set_text("@deepn");
    app.editor_revision += 1;
    listed(&mut app);
    app.key(code(CrosstermKeyCode::Tab));
    let repo = root.path().join("repo");
    assert_eq!(
        app.editor.text(),
        format!("@{}/src/a/b/deepname.rs ", repo.display())
    );
}

#[test]
fn bare_at_waits_for_a_choice_and_directories_continue() {
    let root = tempfile::tempdir().unwrap();
    let mut app = at_app(root.path());
    type_text(&mut app, "@");
    listed(&mut app);
    app.key(code(CrosstermKeyCode::Enter));
    assert_eq!(app.editor.text(), "@", "no guess on a bare @");
    assert!(app.status.contains("choose"), "{}", app.status);
    assert!(app.pending.is_none());

    // Rows: .gitignore, docs/, src/, … — click the second, then enter.
    screen(&mut app, 120, 30);
    let (popup, _) = app.hit_rects.slash_popup.expect("popup drawn");
    app.mouse(
        MouseEventKind::Down(crossterm::event::MouseButton::Left),
        popup.x + 2,
        popup.y + 2,
    );
    app.key(code(CrosstermKeyCode::Enter));
    assert_eq!(app.editor.text(), "@docs/", "a directory adds no space");
    listed(&mut app);
    // The popup now lists the directory's contents, never `docs/` itself.
    let rendered = screen(&mut app, 120, 30);
    assert!(rendered.contains("docs/my notes.md"), "{rendered}");
    assert!(!rendered.contains("src/"), "{rendered}");
    assert!(!rendered.contains(" docs/ "), "{rendered}");
    app.key(code(CrosstermKeyCode::Tab));
    assert_eq!(app.editor.text(), "@\"docs/my notes.md\" ");

    // A directory under the cwd is searched recursively, inserted cwd-relative.
    app.editor.set_text("@src/deepn");
    app.editor_revision += 1;
    listed(&mut app);
    let rendered = screen(&mut app, 120, 30);
    assert!(rendered.contains("src/a/b/deepname.rs"), "{rendered}");
    assert!(!rendered.contains("src/main.rs"), "{rendered}");
    app.key(code(CrosstermKeyCode::Tab));
    assert_eq!(app.editor.text(), "@src/a/b/deepname.rs ");

    app.editor.set_text("@~");
    app.editor_revision += 1;
    listed(&mut app);
    app.key(code(CrosstermKeyCode::Tab));
    assert_eq!(app.editor.text(), "@~/notes/");
    listed(&mut app);
    let rendered = screen(&mut app, 120, 30);
    assert!(rendered.contains("~/notes/todo.md"), "{rendered}");
    app.key(code(CrosstermKeyCode::Enter));
    assert_eq!(app.editor.text(), "@~/notes/todo.md ");

    app.editor.set_text("@../ho");
    app.editor_revision += 1;
    listed(&mut app);
    app.key(code(CrosstermKeyCode::Tab));
    assert_eq!(app.editor.text(), "@../home/");
}

#[test]
fn esc_closes_the_at_popup_and_other_inputs_do_not_open_it() {
    let root = tempfile::tempdir().unwrap();
    let mut app = at_app(root.path());
    type_text(&mut app, "@src");
    listed(&mut app);
    app.key(code(CrosstermKeyCode::Esc));
    assert_eq!(app.editor.mode(), demi_editor::Mode::Insert);
    assert_eq!(app.editor.text(), "@src");
    assert!(!screen(&mut app, 120, 30).contains(" Files ·"));
    type_text(&mut app, "/");
    assert!(app.at_query().is_some(), "typing reopens it");

    for text in ["mail a@b", "/co", "done @x "] {
        app.editor.set_text(text);
        app.editor_revision += 1;
        assert!(app.at_query().is_none(), "{text}");
    }
    app.editor.set_text("@src");
    app.key(code(CrosstermKeyCode::Esc));
    app.key(code(CrosstermKeyCode::Esc));
    assert_eq!(app.editor.mode(), demi_editor::Mode::Normal);
    assert!(app.at_query().is_none(), "normal mode");

    // Before the listing arrives, enter sends the text as typed.
    let mut app = at_app(root.path());
    type_text(&mut app, "@x");
    app.key(code(CrosstermKeyCode::Enter));
    assert!(matches!(app.pending.take(), Some(Work::Send { .. })));
}

#[test]
fn a_quoted_directory_keeps_its_closing_quote_and_completion_continues_inside() {
    let root = tempfile::tempdir().unwrap();
    let mut app = at_app(root.path());
    std::fs::create_dir_all(root.path().join("repo/my dir/sub")).unwrap();
    std::fs::write(root.path().join("repo/my dir/inner.txt"), "").unwrap();
    type_text(&mut app, "@my di");
    // The space ended the token; a quote keeps it open.
    app.editor.set_text("@\"my di");
    app.editor_revision += 1;
    listed(&mut app);
    app.key(code(CrosstermKeyCode::Tab));
    assert_eq!(app.editor.text(), "@\"my dir/\"");
    assert_eq!(app.editor.cursor_offset(), 9, "before the closing quote");
    listed(&mut app);
    type_text(&mut app, "inn");
    assert_eq!(app.editor.text(), "@\"my dir/inn\"");
    listed(&mut app);
    app.key(code(CrosstermKeyCode::Tab));
    assert_eq!(app.editor.text(), "@\"my dir/inner.txt\" ");
}

#[test]
fn a_recalled_message_resends_instead_of_completing_a_path() {
    let root = tempfile::tempdir().unwrap();
    let mut app = at_app(root.path());
    app.history
        .insert("agent-a".into(), vec!["look at @src".to_string()]);
    app.key(code(CrosstermKeyCode::Up));
    assert_eq!(app.editor.text(), "look at @src");
    listed(&mut app);
    assert!(app.at_query().is_none(), "no popup on a recalled entry");
    app.key(code(CrosstermKeyCode::Enter));
    let Some(Work::Send { text, .. }) = app.pending.take() else {
        panic!("enter resends the recalled message");
    };
    assert_eq!(text, "look at @src");
}

#[test]
fn reworded_path_hints_still_clear_before_selection_and_preserve_the_cursor() {
    let root = tempfile::tempdir().unwrap();
    let mut app = at_app(root.path());
    type_text(&mut app, "@");
    app.key(code(CrosstermKeyCode::Tab));
    assert_eq!(app.status, PATH_WAITING);
    assert_eq!(app.status_kind, StatusKind::PathWaiting);
    app.status = "Reworded listing hint".into();
    type_text(&mut app, "m");
    assert!(app.status.is_empty());
    assert_eq!(app.status_kind, StatusKind::Message);
    assert_eq!(app.editor.text(), "@m");
    assert_eq!(app.editor.cursor_offset(), 2);

    app.editor.set_text("@");
    app.editor_revision += 1;
    listed(&mut app);
    app.key(code(CrosstermKeyCode::Enter));
    assert_eq!(app.status, PATH_CHOICE);
    assert_eq!(app.status_kind, StatusKind::PathChoice);
    app.status = "Reworded choice hint".into();
    app.key(code(CrosstermKeyCode::Down));
    assert!(app.status.is_empty());
    assert_eq!(app.status_kind, StatusKind::Message);
    assert!(app.popup.slash_chosen);
    assert_eq!(app.popup.slash_index, 1);
    app.key(code(CrosstermKeyCode::Enter));
    assert_eq!(app.editor.text(), "@docs/");
    assert_eq!(app.editor.cursor_offset(), 6);
    assert!(app.pending.is_none());
}

#[test]
fn path_hints_clear_and_completion_mid_text_keeps_one_space() {
    let root = tempfile::tempdir().unwrap();
    let mut app = at_app(root.path());
    type_text(&mut app, "@");
    listed(&mut app);
    app.key(code(CrosstermKeyCode::Enter));
    assert!(app.status.contains("choose"), "{}", app.status);
    type_text(&mut app, "m");
    assert!(app.status.is_empty(), "hint cleared: {}", app.status);

    app.editor.set_text("@ma rest");
    app.editor.replace(0, 3, "@ma", 3);
    app.editor_revision += 1;
    listed(&mut app);
    app.key(code(CrosstermKeyCode::Tab));
    assert_eq!(app.editor.text(), "@src/main.rs rest");
    assert_eq!(app.editor.cursor_offset(), 13, "after the one space");
}

fn png_image(width: u32, height: u32) -> demi_render::model::Image {
    use base64::Engine as _;
    let img = image::RgbImage::from_pixel(width, height, image::Rgb([30, 140, 60]));
    let mut out = Vec::new();
    img.write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
        .unwrap();
    demi_render::model::Image {
        mime: "image/png".into(),
        data: base64::engine::general_purpose::STANDARD.encode(out),
    }
}

fn image_app(kitty: Option<Kitty>) -> App {
    use demi_render::model::{Item, ItemBody};
    let mut bodies = vec![ItemBody::Assistant("before".into())];
    bodies.push(ItemBody::Image(png_image(100, 100)));
    bodies.extend((0..40).map(|i| ItemBody::Assistant(format!("after {i}"))));
    App {
        transcript_state: TranscriptState {
            kitty,
            transcript: TranscriptView::new(
                bodies
                    .into_iter()
                    .enumerate()
                    .map(|(i, body)| Item {
                        id: i as u64,
                        rev: 0,
                        body,
                    })
                    .collect(),
            ),
            ..TranscriptState::default()
        },
        ..app()
    }
}

/// Draws a frame and returns the bytes the TUI would write for images.
fn draw_images(app: &mut App, terminal: &mut Terminal<TestBackend>) -> Vec<u8> {
    let mut out = Vec::new();
    terminal
        .draw(|f| {
            app.draw(f);
            app.flush_images(&mut out).unwrap();
        })
        .unwrap();
    out
}

fn placeholder_cells(terminal: &Terminal<TestBackend>) -> Vec<(u16, u16, Color)> {
    let buffer = terminal.backend().buffer();
    let area = buffer.area;
    let mut cells = Vec::new();
    for y in 0..area.height {
        for x in 0..area.width {
            let cell = &buffer[(x, y)];
            if cell.symbol().starts_with('\u{10EEEE}') {
                assert_eq!(cell.bg, Color::Reset);
                cells.push((x, y, cell.fg));
            }
        }
    }
    cells
}

#[test]
fn images_are_placed_while_visible_and_cleared_when_scrolled_or_resized() {
    let kitty = Kitty {
        cell_width: 10,
        cell_height: 20,
    };
    let mut app = image_app(Some(kitty));
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    // Scrolled to the top (not following the bottom): the image is visible.
    app.transcript_state.previous_transcript_max = usize::MAX;
    let sent = draw_images(&mut app, &mut terminal);
    let first = String::from_utf8(sent).unwrap();
    assert!(first.starts_with("\x1b_Ga=T,U=1,f=100,t=d,i="), "{first:?}");
    assert!(first.contains(",c=10,r=5,q=2,"), "{first:?}");
    let id: u32 = first["\x1b_Ga=T,U=1,f=100,t=d,i=".len()..]
        .split(',')
        .next()
        .unwrap()
        .parse()
        .unwrap();
    let cells = placeholder_cells(&terminal);
    assert_eq!(cells.len(), 50);
    assert!(
        cells
            .iter()
            .all(|c| c.2 == Color::Indexed((id & 0xff) as u8))
    );

    // Unchanged frame: nothing is sent again.
    app.dirty = true;
    assert!(draw_images(&mut app, &mut terminal).is_empty());

    // Scrolled so only the image's lower rows show: they are drawn, and the
    // image isn't re-sent.
    app.transcript_state.transcript.scroll = 3;
    assert!(draw_images(&mut app, &mut terminal).is_empty());
    assert_eq!(placeholder_cells(&terminal).len(), 30);

    // Scrolled past: no placeholder cells remain, and nothing is deleted
    // (the layout still has it, so scrolling back needs no resend).
    app.transcript_state.transcript.scroll = 6;
    assert!(draw_images(&mut app, &mut terminal).is_empty());
    assert!(placeholder_cells(&terminal).is_empty());

    // A narrow pane re-fits the image: the new size is sent, the old deleted.
    app.transcript_state.transcript.scroll = 0;
    app.focus = Focus::Transcript;
    let mut narrow = Terminal::new(TestBackend::new(9, 30)).unwrap();
    let resent = String::from_utf8(draw_images(&mut app, &mut narrow)).unwrap();
    assert!(
        resent.starts_with(&format!("\x1b_Ga=d,d=I,i={id},q=2\x1b\\")),
        "{resent:?}"
    );
    assert!(resent.contains("\x1b_Ga=T,U=1,f=100,"));

    // After an attach or $EDITOR the screen was re-entered: sent again.
    app.transcript_state.images.forget();
    let again = String::from_utf8(draw_images(&mut app, &mut narrow)).unwrap();
    assert!(again.starts_with("\x1b_Ga=d,d=I,i="), "{again:?}");
    assert!(again.contains("\x1b_Ga=T,U=1,"), "{again:?}");
}

#[test]
fn without_confirmed_graphics_images_are_text_and_no_escapes_are_written() {
    let mut app = image_app(None);
    app.transcript_state.previous_transcript_max = usize::MAX;
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    assert!(draw_images(&mut app, &mut terminal).is_empty());
    assert!(placeholder_cells(&terminal).is_empty());
    let text = screen(&mut app, 100, 30);
    assert!(text.contains("[image: image/png 100×100]"), "{text}");
}
