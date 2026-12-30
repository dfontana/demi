use super::help::LeaderMenu;
use super::test_support::*;
use super::*;
use crate::editor::{self, Mode, Outcome};
use crate::worker::{Completion, Receipt, ReceiptId};
use crossterm::event::KeyCode as CrosstermKeyCode;
use crossterm::event::KeyEvent;
use crossterm::event::KeyModifiers;
use crossterm::event::MouseEventKind;
use demi_protocol::agent::Lifecycle;
use demi_protocol::agent::RunStatus;
use demi_protocol::agent::StopReason;
use demi_protocol::control::AgentControl;
use demi_protocol::control::AgentControlResult;
use demi_protocol::daemon::Disposition;
use demi_protocol::daemon::{SpawnResult, StopMode};
use demi_protocol::event::AgentEvent;
use ratatui::layout::Position;
use serde_json::Value;
use serde_json::json;
use std::collections::BTreeMap;

#[path = "inbox/tests.rs"]
mod inbox_forms;
#[path = "../transcript_selection_tests.rs"]
mod transcript_selection;
use crossterm::event::{KeyEventKind, MouseButton};
use ratatui::backend::TestBackend;
use ratatui::style::{Color, Modifier};
use std::sync::mpsc;

fn key(c: char) -> KeyEvent {
    KeyEvent::new(CrosstermKeyCode::Char(c), KeyModifiers::NONE)
}
fn type_text(app: &mut App, text: &str) {
    for c in text.chars() {
        app.key(key(c));
    }
}
fn code(c: CrosstermKeyCode) -> KeyEvent {
    KeyEvent::new(c, KeyModifiers::NONE)
}
fn ctrl(c: char) -> KeyEvent {
    KeyEvent::new(CrosstermKeyCode::Char(c), KeyModifiers::CONTROL)
}
fn repeat(code: CrosstermKeyCode) -> KeyEvent {
    KeyEvent::new_with_kind(code, KeyModifiers::NONE, KeyEventKind::Repeat)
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
    let mut wire = serde_json::to_value(with_message(request.clone(), message)).unwrap();
    wire["body"]["request"]["requestedSchema"]["properties"]["answer"] = answer_schema;
    serde_json::from_value(wire).unwrap()
}
fn with_message(request: InteractionRequest, message: &str) -> InteractionRequest {
    let mut wire = serde_json::to_value(request).unwrap();
    wire["body"]["request"]["message"] = json!(message);
    serde_json::from_value(wire).unwrap()
}
fn screen(app: &mut App, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|f| app.draw(f)).unwrap();
    let buffer = terminal.backend().buffer();
    buffer_rows(buffer).join("\n")
}
fn row_text(buffer: &ratatui::buffer::Buffer, y: u16) -> String {
    (0..buffer.area.width)
        .map(|x| buffer[(x, y)].symbol())
        .collect()
}
fn buffer_rows(buffer: &ratatui::buffer::Buffer) -> Vec<String> {
    (0..buffer.area.height)
        .map(|y| row_text(buffer, y))
        .collect()
}
fn leader_menu(app: &App) -> Option<LeaderMenu> {
    app.leader.as_ref().map(|leader| leader.menu)
}
fn leader_scroll(app: &App) -> u16 {
    app.leader.as_ref().map_or(0, |leader| leader.scroll)
}

#[test]
fn input_reporting_excludes_passive_terminal_events_and_clears_on_handoff() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent};
    let key = |kind| {
        Event::Key(KeyEvent::new_with_kind(
            KeyCode::Enter,
            KeyModifiers::NONE,
            kind,
        ))
    };
    let mouse = |kind| {
        Event::Mouse(MouseEvent {
            kind,
            column: 0,
            row: 0,
            modifiers: KeyModifiers::NONE,
        })
    };
    for event in [
        key(KeyEventKind::Press),
        key(KeyEventKind::Repeat),
        mouse(MouseEventKind::Down(MouseButton::Left)),
        mouse(MouseEventKind::ScrollDown),
        Event::Paste("deliberate".into()),
    ] {
        assert!(deliberate_input(&event), "{event:?}");
    }
    for event in [
        key(KeyEventKind::Release),
        mouse(MouseEventKind::Up(MouseButton::Left)),
        mouse(MouseEventKind::Moved),
        Event::Resize(100, 24),
        Event::FocusGained,
        Event::FocusLost,
    ] {
        assert!(!deliberate_input(&event), "{event:?}");
    }

    let (tx, rx) = std::sync::mpsc::channel();
    let reporter = || -> InputReporter {
        let tx = tx.clone();
        Box::new(move |tick| tx.send(tick).map_err(|e| e.to_string()))
    };

    let mut app = app();
    app.link.state = Link::Up;
    app.link.input_reporter = Some(reporter());
    app.report_input_if_due();
    assert!(rx.try_recv().is_err(), "feed and render are not input");
    app.link.last_input_monotonic_ms = Some(123);
    app.report_input_if_due();
    assert_eq!(rx.try_recv().unwrap(), Some(123));
    app.report_input_if_due();
    assert!(rx.try_recv().is_err(), "unchanged input");

    app.lost("feed lost".into());
    assert!(app.link.input_reporter.is_none());
    app.report_input_if_due();
    assert!(rx.try_recv().is_err(), "no report while down");
    app.link.state = Link::Up;
    app.link.input_reporter = Some(reporter());
    app.report_input_if_due();
    assert_eq!(
        rx.try_recv().unwrap(),
        Some(123),
        "reconnect never renews the tick"
    );

    app.begin_terminal_handoff();
    assert!(!app.visible);
    assert_eq!(rx.try_recv().unwrap(), None);
    app.finish_terminal_handoff();
    assert!(app.visible);
    app.report_input_if_due();
    assert!(rx.try_recv().is_err(), "return is not input");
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

fn header_lines(agent: &AgentRow, width: u16) -> [String; 4] {
    let mut app = App {
        agents: vec![agent.clone()],
        selected: Some(agent.id.clone()),
        link: LinkState {
            connected: true,
            state: Link::Up,
            ..LinkState::default()
        },
        ..App::default()
    };
    app.chat_header.tags.observe(&app.agents);
    let mut terminal = Terminal::new(TestBackend::new(width, 4)).unwrap();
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
    header_lines(agent, 160)[2].clone()
}

#[test]
fn snapshot_selects_and_tracks_the_ensured_primary_by_id() {
    let mut peer = row("older-peer");
    peer.role = Role::Director;
    let mut primary = row("new-primary");
    primary.role = Role::Director;
    let mut app = App::default();
    app.notify(Notification::Row(peer.clone()));
    assert_eq!(
        app.selected,
        Some(peer.id.clone()),
        "feed may seed provisional focus"
    );
    app.apply_snapshot(Ok(Snapshot {
        agents: vec![peer.clone(), primary.clone()],
        primary_director_id: Some(primary.id.clone()),
        ..Snapshot::default()
    }));
    assert_eq!(app.selected, Some(primary.id.clone()));

    let mut retired = primary.clone();
    retired.role = Role::Worker;
    let mut replacement = row("replacement-primary");
    replacement.role = Role::Director;
    app.apply_snapshot(Ok(Snapshot {
        agents: vec![peer.clone(), retired, replacement.clone()],
        primary_director_id: Some(replacement.id.clone()),
        ..Snapshot::default()
    }));
    assert_eq!(app.selected, Some(replacement.id.clone()));

    app.selected = Some(peer.id.clone());
    app.apply_snapshot(Ok(Snapshot {
        agents: vec![peer.clone(), replacement.clone()],
        primary_director_id: Some(replacement.id),
        ..Snapshot::default()
    }));
    assert_eq!(app.selected, Some(peer.id));
}

#[test]
fn replacing_the_cached_primary_requests_a_snapshot_and_deselects_its_retired_id() {
    let mut primary = row("primary");
    primary.role = Role::Director;
    let mut app = App {
        agents: vec![primary.clone()],
        selected: Some(primary.id.clone()),
        primary_director_id: Some(primary.id.clone()),
        ..App::default()
    };
    app.link.state = Link::Up;
    app.link.connected = true;

    let mut retired = primary.clone();
    retired.role = Role::Worker;
    app.notify(Notification::Row(retired));
    assert_eq!(app.selected, None, "do not keep targeting the retired root");
    assert!(
        app.link.lists_due,
        "fetch the replacement primary from an authoritative snapshot"
    );
}

#[test]
fn director_create_receipt_keeps_focus_across_unrelated_row_before_created_row() {
    let mut primary = row("primary");
    primary.role = Role::Director;
    let mut child = row("primary-worker");
    child.parent_id = Some(primary.id.clone());
    let mut app = App {
        agents: vec![primary, child.clone()],
        selected: Some(child.id.clone()),
        primary_director_id: Some("primary".into()),
        ..App::default()
    };
    app.complete(Completion::DirectorCreated {
        requested_name: "new peer".into(),
        requested_repo_keys: Vec::new(),
        result: Ok(SpawnResult {
            id: "created-root".into(),
            name: "new peer".into(),
        }),
    });
    assert_eq!(app.selected, Some("created-root".into()));

    app.notify(Notification::Row(row("unrelated")));
    assert_eq!(app.selected, Some("created-root".into()));
    assert_eq!(app.pending_root_focus, Some("created-root".into()));

    let mut created = row("created-root");
    created.role = Role::Director;
    app.notify(Notification::Row(created));
    assert_eq!(app.selected, Some("created-root".into()));
    assert_eq!(app.pending_root_focus, None);
}

#[test]
fn reconnect_clears_link_problem_without_touching_notice() {
    let mut app = app();
    app.notice(message::Severity::Info, "Disconnected other action");
    app.lost("Disconnected; reconnecting…".into());
    let (_tx, rx) = mpsc::channel();
    app.subscribed(Ok(Box::new(FakeSubscription(Some(rx)))));
    assert_eq!(app.notice_text(), "Disconnected other action");
    assert!(app.link.connected && app.link.state == Link::Up);
    assert!(app.link.problem.is_none());
    assert!(app.link.lists_due && app.transcript.hydrate_due);
}

#[test]
fn losing_the_connection_records_the_problem_and_preserves_the_reconnect_delay() {
    let mut app = app();
    app.key(key(' '));
    app.key(key('a'));
    app.key(key('k'));
    let before = Instant::now();
    app.lost("new connection-loss wording".into());
    let after = Instant::now();
    assert_eq!(
        app.link.problem.as_deref(),
        Some("new connection-loss wording")
    );
    assert!(!app.link.connected && !app.kill_armed());
    assert!(
        matches!(app.link.state, Link::Down(at) if at >= before + RECONNECT && at <= after + RECONNECT)
    );
    app.link.state = Link::Subscribing;
    app.lost("another loss while reconnecting".into());
    assert_eq!(app.link.state, Link::Subscribing);
    assert_eq!(
        app.link.problem.as_deref(),
        Some("another loss while reconnecting")
    );
}

#[test]
fn kill_requires_a_visible_confirmation_and_keeps_ownership_after_a_notice() {
    let mut app = app();
    app.key(key(' '));
    app.key(key('a'));
    app.key(key('k'));
    assert!(app.kill_armed());
    app.key(code(CrosstermKeyCode::Enter));
    assert!(app.pending.is_none(), "cannot accept before painting");
    let text = screen(&mut app, 40, 18);
    for label in [
        "Kill agent-a?",
        "Keep its log and workspace.",
        "Enter kill",
        "Esc Cancel",
    ] {
        assert!(text.contains(label), "{label}: {text}");
    }
    app.notice(message::Severity::Warning, "An unrelated notice");
    assert!(app.kill_armed());
    app.key(code(CrosstermKeyCode::Enter));
    assert!(matches!(
        app.pending,
        Some(Work::Stop { ref id, mode: StopMode::Kill, .. }) if id == &AgentId::from("agent-a")
    ));
    assert!(!app.kill_armed());
}

#[test]
fn kill_revalidates_selection_target_and_connection_on_accept() {
    for change in 0..5 {
        let mut app = app();
        app.key(key(' '));
        app.key(key('a'));
        app.key(key('k'));
        screen(&mut app, 40, 12);
        match change {
            0 => app.selected = Some("agent-b".into()),
            1 => {
                app.agents.remove(0);
            }
            2 => app.agents[0].name = "renamed".into(),
            3 => app.agents[0].lifecycle = Lifecycle::Exited,
            _ => app.link.connected = false,
        }
        app.key(code(CrosstermKeyCode::Enter));
        assert!(!app.kill_armed() && app.pending.is_none(), "case {change}");
    }
}

#[test]
fn catalog_completion_does_not_replace_an_unrelated_notice() {
    let mut app = app();
    app.editor.set_text("/custom");
    app.submit_input(Submission::new(
        "agent-a".into(),
        "/custom".into(),
        SendMode::Auto,
        0,
    ));
    assert!(app.popup.deferred_slash.is_some());
    app.editor.set_text("/custom edited");
    app.editor_revision += 1;
    app.notice(message::Severity::Info, "Loading slash commands…");
    app.complete(Completion::Commands {
        id: "agent-a".into(),
        result: Ok(Vec::new()),
    });
    assert_eq!(app.notice_text(), "Loading slash commands…");
    assert_eq!(app.editor.text(), "/custom edited");
    assert!(app.pending.is_none() && app.popup.deferred_slash.is_none());
}

fn dispatch_queued_send(app: &mut App) -> (ReceiptId, Submission) {
    let Some(Work::Send(submission)) = app.pending.take() else {
        panic!("no Send queued");
    };
    (app.register_send(&submission), submission)
}

#[test]
fn repeated_enter_cannot_resend_after_an_unconfirmed_receipt() {
    let mut app = app();
    app.focus = Focus::Input;
    app.editor.set_text("Check the build.");
    let enter = code(CrosstermKeyCode::Enter);
    app.key(enter);
    let (key, submitted) = dispatch_queued_send(&mut app);
    app.key(repeat(CrosstermKeyCode::Enter));
    assert!(app.pending.is_none() && app.mutation_pending());
    app.complete_receipt(Receipt::Sent {
        id: submitted.id,
        key,
        result: Err(OperationError::Unconfirmed("lost receipt".into())),
    });
    app.key(repeat(CrosstermKeyCode::Enter));
    assert!(app.pending.is_none() && !app.mutation_pending());
    assert_eq!(app.editor.text(), "Check the build.");
    app.key(KeyEvent::new_with_kind(
        CrosstermKeyCode::Enter,
        KeyModifiers::SHIFT,
        KeyEventKind::Repeat,
    ));
    assert!(
        app.editor.text().contains('\n'),
        "editor newline still repeats"
    );
    app.key(enter);
    assert!(matches!(app.pending, Some(Work::Send(_))));
}

#[test]
fn escape_cancels_only_the_current_deferred_slash_even_with_modal_input() {
    let mut app = app();
    app.focus = Focus::Input;
    app.editor.set_text("/compact");
    app.key(code(CrosstermKeyCode::Enter));
    assert!(app.popup.deferred_slash.is_some());
    let revision = app.editor_revision;
    app.notice(message::Severity::Info, "Read me before cancelling");
    assert!(app.message.open());
    let escape = code(CrosstermKeyCode::Esc);
    app.key(escape);
    assert!(!app.message.is_open() && app.popup.deferred_slash.is_some());

    // A kitty release is not the input's Escape.
    app.key(KeyEvent {
        kind: KeyEventKind::Release,
        ..escape
    });
    assert!(app.popup.deferred_slash.is_some());
    app.key(escape);
    assert!(app.popup.deferred_slash.is_none());
    assert_eq!(app.notice_text(), "Submission cancelled; draft retained");

    app.complete(Completion::Commands {
        id: "agent-a".into(),
        result: Ok(commands(&[("compact", "compact")])),
    });
    assert!(app.pending.is_none() && !app.mutation_pending());
    assert_eq!(app.editor.text(), "/compact");
    assert_eq!(app.editor_revision, revision);
}

#[test]
fn deferred_slash_cannot_run_after_a_visit_to_a_different_chat() {
    let mut app = app();
    app.focus = Focus::Input;
    app.editor.set_text("/compact");
    app.key(code(CrosstermKeyCode::Enter));
    assert!(app.popup.deferred_slash.is_some());
    app.selected = Some("agent-b".into());
    app.sync_editor_agent();
    app.selected = Some("agent-a".into());
    app.sync_editor_agent();
    app.complete(Completion::Commands {
        id: "agent-a".into(),
        result: Ok(commands(&[("compact", "compact")])),
    });
    assert!(app.pending.is_none() && app.popup.deferred_slash.is_none());
    assert_eq!(app.editor.text(), "/compact");
}

#[test]
fn deferred_slash_runs_the_unchanged_command_once_despite_an_unrelated_notice() {
    let mut app = app();
    app.editor.set_text("/custom");
    app.submit_input(Submission::new(
        "agent-a".into(),
        "/custom".into(),
        SendMode::FollowUp,
        0,
    ));
    app.notice(message::Severity::Info, "Unrelated notice");
    app.complete(Completion::Commands {
        id: "agent-a".into(),
        result: Ok(Vec::new()),
    });
    assert!(
        matches!(app.pending, Some(Work::Send(Submission { ref text, mode: SendMode::FollowUp, revision: 0, .. })) if text == "/custom")
    );
    assert_eq!(app.notice_text(), "Unrelated notice");
    assert!(
        app.operation_progress()
            .iter()
            .any(|progress| progress.text.contains("agent-a"))
    );
    assert_eq!(app.editor.text(), "/custom");
    assert!(app.popup.deferred_slash.is_none());
}

#[test]
fn space_a_d_is_delete_not_the_retired_terminal_dispatch() {
    let mut app = app();
    app.key(key(' '));
    app.key(key('a'));
    let action = app.key(key('d'));

    // agent-a is running, so deletion is refused before any dialog.
    assert!(
        app.notice_text().starts_with("Cannot delete agent-a"),
        "{}",
        app.notice_text()
    );
    assert!(action.is_none());
    assert!(app.pending.is_none());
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
                app.key(KeyEvent::new(CrosstermKeyCode::Enter, KeyModifiers::NONE));
                app.inbox.editor.set_text("abcdef");
            } else {
                app.focus = Focus::Input;
                app.editor.set_text("abcdef");
            }
            let revision = if inbox {
                app.inbox.revision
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
                    app.inbox.editor.text()
                } else {
                    app.editor.text()
                };
                assert_eq!(text, expected, "inbox={inbox}, {code:?}, {kind:?}");
                assert!(app.pending.is_none());
            }
            assert_eq!(
                if inbox {
                    app.inbox.revision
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
        assert_eq!(app.focus, Focus::Transcript);
        assert!(app.pending.is_none());
    }
}

#[test]
fn composer_counts_confirmed_work_only_in_the_selected_branch() {
    let mut app = nested_app();
    app.link.state = Link::Up;
    let mut peer = row("peer");
    peer.role = Role::Director;
    peer.status = RunStatus::Thinking;
    let mut peer_child = tree_agent("peer-child", "peer-child", Some("peer"));
    peer_child.status = RunStatus::Tool;
    app.agents.extend([peer, peer_child]);
    app.agents[3].status = RunStatus::Compacting; // unrooted
    assert_eq!(app.confirmed_composer_activity(), None);

    app.agents[0].status = RunStatus::Thinking;
    assert_eq!(
        app.confirmed_composer_activity(),
        Some(vec![]),
        "the root animates but is not counted"
    );
    app.agents[1].lifecycle = Lifecycle::Queued;
    app.agents[1].status = RunStatus::Starting;
    app.agents[2].lifecycle = Lifecycle::Stopped(demi_protocol::agent::StopReason::User);
    app.agents[2].status = RunStatus::Thinking;
    assert_eq!(
        app.confirmed_composer_activity(),
        Some(vec![]),
        "queued and stopped descendants do not count"
    );

    app.agents[0].status = RunStatus::Idle;
    app.agents[2].lifecycle = Lifecycle::Running;
    assert_eq!(
        app.confirmed_composer_activity(),
        Some(vec![&app.agents[2]]),
        "working grandchild counts through a non-working parent"
    );
    app.agents[1].lifecycle = Lifecycle::Starting;
    app.selected = Some("sub-1".into());
    assert_eq!(
        app.confirmed_composer_activity(),
        Some(vec![]),
        "a working leaf animates without counting its parent"
    );
    app.agents[2].status = RunStatus::Idle;
    assert_eq!(app.confirmed_composer_activity(), None, "busy parent only");
    app.selected = Some("peer-child".into());
    assert_eq!(
        app.confirmed_composer_activity(),
        Some(vec![]),
        "switching trees excludes prior activity and the new parent"
    );
    app.selected = Some("solo".into());
    assert_eq!(
        app.confirmed_composer_activity(),
        None,
        "no director is selected in an unrooted chat"
    );
}

#[test]
fn composer_counts_only_descendants_then_stops_on_an_idle_leaf() {
    let mut app = nested_app();
    app.link.state = Link::Up;
    app.reduce_motion = false;
    app.agents[0].status = RunStatus::Tool;
    let mut sibling = tree_agent("sibling", "sub-1", Some("worker-1"));
    sibling.status = RunStatus::Thinking;
    app.agents.push(sibling);
    app.agents[1].status = RunStatus::Thinking;
    app.agents[2].status = RunStatus::Tool;
    app.selected = Some("worker-1".into());
    app.sync_editor_agent();
    let start = Instant::now();
    let rendered = screen(&mut app, 54, 28);
    assert!(rendered.contains(" 2 others ··●●●··"), "{rendered}");
    app.tick_work_echo(start);
    assert!(app.work_echo_wait(start).is_some());

    app.agents[2].status = RunStatus::Idle;
    app.selected = Some("sub-1".into());
    app.sync_editor_agent();
    let now = start + Duration::from_millis(50);
    assert!(!app.tick_work_echo(now));
    let rendered = screen(&mut app, 54, 28);
    let rule = rendered
        .lines()
        .nth(usize::from(app.hit_rects.input_rect.y))
        .unwrap();
    assert_eq!(rule, "─".repeat(54));
    assert_eq!(app.work_echo_wait(now), None);
    assert!(!app.tick_work_echo(now + Duration::from_millis(50)));
    assert_eq!(app.selected, Some("sub-1".into()));
}

#[test]
fn composer_never_infers_work_across_a_broken_branch() {
    let mut app = nested_app();
    app.link.state = Link::Up;
    app.agents[2].status = RunStatus::Tool;
    app.agents[1].lifecycle = Lifecycle::Parked { auto: None };
    app.agents[1].status = RunStatus::Thinking;
    assert_eq!(
        app.confirmed_composer_activity(),
        Some(vec![&app.agents[2]])
    );

    app.agents[1].parent_id = Some("missing".into());
    assert_eq!(app.confirmed_composer_activity(), None);
    app.selected = Some("sub-1".into());
    assert_eq!(app.confirmed_composer_activity(), None);
    app.selected = Some("director".into());
    app.agents
        .push(tree_agent("worker-1", "duplicate", Some("director")));
    assert_eq!(app.confirmed_composer_activity(), None);
}

#[test]
fn running_and_idle_composer_have_the_same_transcript_and_editor_layout() {
    let mut app = nested_app();
    app.link.state = Link::Up;
    for (width, height) in [(40, 22), (54, 28), (120, 24)] {
        app.agents[1].status = RunStatus::Idle;
        let idle = screen(&mut app, width, height);
        let geometry = (app.hit_rects.transcript_inner, app.hit_rects.input_rect);
        app.agents[1].status = RunStatus::Thinking;
        let active = screen(&mut app, width, height);
        assert_eq!(
            geometry,
            (app.hit_rects.transcript_inner, app.hit_rects.input_rect)
        );
        assert_ne!(idle, active);
        assert!(active.contains("worker-1"), "{active}");
        assert_eq!(idle.lines().last(), active.lines().last());
    }
}

#[test]
fn known_director_create_failure_retains_the_exact_form_submission() {
    let mut app = app();
    assert!(app.queue(Work::DirectorCreate {
        name: "New director".into(),
        repo_keys: vec!["repo-a".into(), "repo-b".into()],
    }));
    app.pending.take();
    app.complete(Completion::DirectorCreated {
        requested_name: "New director".into(),
        requested_repo_keys: vec!["repo-a".into(), "repo-b".into()],
        result: Err(OperationError::Refused(
            "Repository choice unavailable".into(),
        )),
    });
    let dialog = app.director_create.as_ref().unwrap();
    assert_eq!(dialog.name, "New director");
    assert_eq!(
        dialog
            .checked
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        ["repo-a", "repo-b"]
    );
    assert_eq!(
        dialog.issue.as_ref().unwrap().1,
        "Repository choice unavailable"
    );
    assert!(app.issue_origins().next().is_none());
}

#[test]
fn slash_catalog_failure_stops_waiting_and_does_not_replay_the_deferred_submission() {
    let mut app = app();
    app.focus = Focus::Input;
    app.editor.set_text("/review");
    let id = AgentId::from("agent-a");
    app.submit_input(Submission::new(
        id.clone(),
        "/review".into(),
        SendMode::Auto,
        app.editor_revision,
    ));
    assert!(app.popup.deferred_slash.is_some());
    app.complete(Completion::Commands {
        id: id.clone(),
        result: Err("catalog unavailable".into()),
    });
    assert!(app.popup.deferred_slash.is_none());
    assert_eq!(app.editor.text(), "/review");
    assert_eq!(app.slash_catalog_error(&id), Some("catalog unavailable"));
    app.complete(Completion::Commands {
        id: id.clone(),
        result: Ok(commands(&[("review", "prompt")])),
    });
    assert_eq!(app.slash_catalog_error(&id), None);
    assert!(app.pending.is_none());
    assert_eq!(app.editor.text(), "/review");
}

#[test]
fn compaction_receipt_does_not_complete_another_wait_or_clear_new_drafts() {
    let mut app = app();
    let a = AgentId::from("agent-a");
    let b = AgentId::from("agent-b");
    app.focus = Focus::Input;
    let key = app.receipt_key();
    app.compacting.insert(
        a.clone(),
        sync::CompactionWait {
            owner: sync::CompactionOwner::Slash(key),
            observed_start: false,
        },
    );
    app.paste("new A draft");
    let submission = Submission::new(
        a.clone(),
        "new A draft".into(),
        SendMode::Auto,
        app.editor_revision,
    );
    assert!(
        !app.queue(Work::Send(submission)),
        "before native admission, a Send could overtake /compact"
    );
    assert_eq!(app.editor.text(), "new A draft");
    app.selected = Some(b.clone());
    app.sync_editor_agent();
    let other_key = app.receipt_key();
    app.compacting.insert(
        b.clone(),
        sync::CompactionWait {
            owner: sync::CompactionOwner::Slash(other_key),
            observed_start: false,
        },
    );
    app.paste("new B draft");
    app.command_lane = sync::CommandLane::Background;
    let reply = demi_protocol::control::CompactResult {
        tokens_before: Some(12),
        estimated_tokens_after: Some(2),
    };
    app.complete_receipt(Receipt::Compacted {
        id: a.clone(),
        key: other_key,
        generation: Some(0),
        result: Ok(reply.clone()),
    });
    assert!(app.compacting.contains_key(&a));
    app.complete_receipt(Receipt::Compacted {
        id: a.clone(),
        key,
        generation: Some(0),
        result: Ok(reply),
    });
    assert_eq!(app.command_lane, sync::CommandLane::Background);
    assert!(!app.compacting.contains_key(&a));
    assert!(app.compacting.contains_key(&b));
    assert_eq!(app.selected, Some(b));
    assert_eq!(app.editor.text(), "new B draft");
    app.selected = Some(a);
    app.sync_editor_agent();
    assert_eq!(app.editor.text(), "new A draft");
}

#[test]
fn compact_refusal_is_visible_after_fresh_clears_the_previous_progress() {
    let mut app = app();
    let id = app.selected.clone().unwrap();
    let key = app.receipt_key();
    app.observe_conversation_epoch(&id, 1);
    app.complete_receipt(Receipt::Compacted {
        key,
        id,
        generation: Some(0),
        result: Err(OperationError::Refused("conversation changed".into())),
    });
    assert!(app.notice_text().contains("refused: conversation changed"));
}

#[test]
fn successful_send_and_inbox_response_clear_only_matching_progress() {
    let mut sent = app();
    sent.editor.set_text("prompt");
    sent.submit_input(Submission::new(
        "agent-a".into(),
        "prompt".into(),
        SendMode::Auto,
        0,
    ));
    assert_eq!(
        sent.operation_progress()[0].owner,
        sync::ProgressOwner::Send("agent-a".into())
    );
    let (key, submission) = dispatch_queued_send(&mut sent);
    sent.complete_receipt(Receipt::Sent {
        id: submission.id,
        key,
        result: Ok(Disposition::Sent),
    });
    assert_eq!(
        sent.notice_text(),
        "",
        "no success-only acknowledgement remains"
    );
    assert!(
        sent.editor.text().is_empty(),
        "send success still clears its draft"
    );
    assert!(!sent.mutation_pending());
    assert!(sent.operation_progress().is_empty());

    let mut answered = app();
    answered.inbox.requests = vec![text_request("A", "agent-a")];
    answered.open_inbox();
    answered.inbox.editor.set_text("answer");
    let revision = answered.inbox.revision;
    answered.answer_inbox(false);
    assert_eq!(
        answered.operation_progress()[0].owner,
        sync::ProgressOwner::Answer("agent-a".into(), "A".into())
    );
    assert!(matches!(
        answered.pending.take(),
        Some(Work::Respond { .. })
    ));
    answered.complete(Completion::Responded {
        agent: "agent-a".into(),
        id: "A".into(),
        revision,
        result: Ok(()),
    });
    assert_eq!(answered.notice_text(), "Answer accepted");
    assert!(answered.inbox.editor.text().is_empty());
    assert!(!answered.mutation_pending());

    let mut newer_status = app();
    newer_status.editor.set_text("prompt");
    newer_status.submit_input(Submission::new(
        "agent-a".into(),
        "prompt".into(),
        SendMode::Auto,
        0,
    ));
    newer_status.notice(message::Severity::Info, "A newer actionable status");
    let (key, submission) = dispatch_queued_send(&mut newer_status);
    newer_status.complete_receipt(Receipt::Sent {
        id: submission.id,
        key,
        result: Ok(Disposition::Sent),
    });
    assert_eq!(newer_status.notice_text(), "A newer actionable status");

    let mut failed_answer = app();
    failed_answer.inbox.requests = vec![text_request("A", "agent-a")];
    failed_answer.open_inbox();
    failed_answer.answer_inbox(false);
    let revision = failed_answer.inbox.revision;
    failed_answer.complete(Completion::Responded {
        agent: "agent-a".into(),
        id: "A".into(),
        revision,
        result: Err("answer refused".into()),
    });
    assert!(failed_answer.notice_text().starts_with("Answer refused"));
    assert!(failed_answer.issue_origins().next().is_none());
}

/// STATUS's Esc-before-a-send-reply limit: an accepted send empties the draft
/// it sent, but it must not undo what the owner did with the input while that
/// send was in flight.
#[test]
fn accepted_send_clears_its_draft_without_undoing_an_earlier_esc() {
    let mut app = app();
    app.focus = Focus::Input;
    app.paste("first message");
    app.key(code(CrosstermKeyCode::Enter));
    let (receipt_key, Submission { text, .. }) = dispatch_queued_send(&mut app);
    assert_eq!(text, "first message");

    // Esc while the send is still in flight: the input leaves Insert mode.
    app.key(code(CrosstermKeyCode::Esc));
    assert!(!app.editor.is_inserting());

    app.complete_receipt(Receipt::Sent {
        id: "agent-a".into(),
        key: receipt_key,
        result: Ok(Disposition::Sent),
    });
    assert!(
        app.editor.text().is_empty(),
        "an accepted send still clears the draft it sent"
    );
    assert!(
        !app.editor.is_inserting(),
        "the accepted reply must not restore the Insert mode Esc left"
    );
    let rendered = screen(&mut app, 80, 20);
    assert!(
        rendered.contains("NORMAL") && !rendered.contains("INSERT"),
        "the input footer must stay in Normal mode: {rendered}"
    );

    // Typing again still works: `i` enters Insert on the emptied draft.
    app.key(key('i'));
    assert!(app.editor.is_inserting());
    type_text(&mut app, "next");
    assert_eq!(app.editor.text(), "next");
}

/// What the owner types after Enter is the next message: the earlier send's
/// reply must neither wipe it nor send anything again.
#[test]
fn typing_after_enter_survives_the_accepted_reply_of_the_earlier_send() {
    let mut app = app();
    app.focus = Focus::Input;
    app.paste("first message");
    app.key(code(CrosstermKeyCode::Enter));
    let (receipt_key, Submission { text, .. }) = dispatch_queued_send(&mut app);

    app.key(code(CrosstermKeyCode::Esc));
    app.key(key('i'));
    type_text(&mut app, " second message");

    app.complete_receipt(Receipt::Sent {
        id: "agent-a".into(),
        key: receipt_key,
        result: Ok(Disposition::Sent),
    });
    assert_eq!(text, "first message", "only the queued text was sent");
    assert_eq!(
        app.editor.text(),
        "first message second message",
        "a reply must not wipe a draft edited after Enter"
    );
    assert!(
        app.pending.is_none(),
        "an accepted reply must not queue the send again"
    );
}

/// A confirmed answer retires the exact form without making a second
/// request submit-ready behind the same Enter key.
#[test]
fn accepted_inbox_answer_retires_its_form_before_the_close_push() {
    let mut app = app();
    app.inbox.requests = vec![text_request("A", "agent-a"), text_request("B", "agent-b")];
    app.open_inbox();
    app.key(code(CrosstermKeyCode::Enter));
    assert!(app.inbox.editor.is_inserting());
    type_text(&mut app, " yes");
    app.key(code(CrosstermKeyCode::Enter));
    let Some(Work::Respond { revision, .. }) = app.pending.take() else {
        panic!("Enter did not queue the answer")
    };

    // Esc while the answer is in flight: Helix Insert->Normal, still in the form.
    app.key(code(CrosstermKeyCode::Esc));
    assert!(!app.inbox.editor.is_inserting());
    assert_eq!(app.focus, Focus::Inbox);
    assert!(screen(&mut app, 120, 40).contains("NORMAL"));

    app.complete(Completion::Responded {
        agent: "agent-a".into(),
        id: "A".into(),
        revision,
        result: Ok(()),
    });
    let rendered = screen(&mut app, 120, 40);
    assert!(rendered.contains("Answer accepted"), "{rendered}");
    assert!(!rendered.contains("default-A yes"), "{rendered}");
    app.notify(closed("A", "agent-a", 2));
    app.key(code(CrosstermKeyCode::Enter));
    assert!(app.pending.is_none());
    app.key(code(CrosstermKeyCode::Esc));
    app.key(code(CrosstermKeyCode::Enter));
    assert!(app.inbox_editor_active() && app.inbox.editor.is_inserting());
    type_text(&mut app, " yes");
    app.key(code(CrosstermKeyCode::Enter));
    let Some(Work::Respond { id, response, .. }) = app.pending.take() else {
        panic!("Enter did not queue the next answer")
    };
    assert_eq!(id, RequestId::from("B"));
    assert_eq!(
        serde_json::to_value(response).unwrap()["response"]["content"]["answer"],
        "default-B yes"
    );
}

#[test]
fn composer_send_failure_and_connection_loss_preserve_unconfirmed_recovery() {
    let mut app = app();
    app.link.state = Link::Up;
    app.agents[0].role = Role::Director;
    app.editor.set_text("keep this draft");
    app.submit_input(Submission::new(
        "agent-a".into(),
        "keep this draft".into(),
        SendMode::Auto,
        0,
    ));
    assert_eq!(
        app.confirmed_composer_activity(),
        None,
        "an optimistic send is not confirmed work"
    );
    let (key, submitted) = dispatch_queued_send(&mut app);
    app.complete_receipt(Receipt::Sent {
        id: submitted.id,
        key,
        result: Err(OperationError::Unconfirmed("send receipt lost".into())),
    });
    assert_eq!(app.confirmed_composer_activity(), None);
    assert_eq!(app.notice_text(), "Send to agent-a not confirmed");
    assert!(app.editor.text().contains("keep this draft"));

    let mut busy = row("agent-a");
    busy.role = Role::Director;
    busy.status = RunStatus::Thinking;
    app.notify(Notification::Row(busy));
    assert_eq!(
        app.confirmed_composer_activity(),
        None,
        "an unresolved send takes precedence even on a fresh busy push"
    );
    app.lost("Disconnected: test; reconnecting…".into());
    assert_eq!(
        app.confirmed_composer_activity(),
        None,
        "stale busy rows stop on connection loss"
    );
    assert_eq!(
        app.issue_origins().next(),
        Some(&message::RecoveryOrigin::Send("agent-a".into()))
    );
}

#[test]
fn echo_ticks_on_absolute_phase_and_stops_for_stale_muted_or_waiting_rows() {
    let start = Instant::now();
    let ms = Duration::from_millis;
    let mut app = nested_app();
    app.reduce_motion = false;
    app.link.state = Link::Up;
    assert!(!app.tick_work_echo(start));

    app.agents[1].status = RunStatus::Thinking;
    let mut terminal = Terminal::new(TestBackend::new(54, 28)).unwrap();
    let paint = |app: &mut App, terminal: &mut Terminal<TestBackend>| {
        terminal.draw(|frame| app.draw(frame)).unwrap();
        let buffer = terminal.backend().buffer();
        let y = app.hit_rects.input_rect.y;
        let mut echo = (0..buffer.area.width)
            .rev()
            .map(|x| (x, buffer[(x, y)].symbol()))
            .take_while(|(_, glyph)| matches!(*glyph, "─" | "·" | "•" | "●"))
            .filter(|(_, glyph)| *glyph != "─")
            .map(|(x, glyph)| (x, glyph.to_owned()))
            .collect::<Vec<_>>();
        echo.reverse();
        echo
    };
    let first = paint(&mut app, &mut terminal);
    let first_x = first[0].0;
    assert!(!app.tick_work_echo(start));
    assert_eq!(app.work_echo.until_step(start + ms(19)), Some(ms(31)));
    let frames = [
        "··●●●··",
        "·•●●●•·",
        "·•●●●•·",
        "•●●•●●•",
        "•●●•●●•",
        "●●●·●●●",
        "●●•·•●●",
        "●●•·•●●",
        "●•···•●",
        "●•···•●",
        "●·····●",
        "•·····•",
        "•··•··•",
        "···•···",
        "··•●•··",
        "··•●•··",
        "··●●●··",
    ];
    let expect_frame = |app: &mut App, terminal: &mut Terminal<TestBackend>, frame: &str| {
        assert_eq!(
            paint(app, terminal),
            (first_x..)
                .zip(frame.chars().map(|c| c.to_string()))
                .collect::<Vec<_>>()
        );
    };
    for (step, &frame) in frames.iter().enumerate() {
        // The one irregularly late poll must not shift subsequent deadlines.
        let offset = if step == 1 {
            assert!(!app.tick_work_echo(start + ms(49)));
            27
        } else {
            0
        };
        let changed = app.tick_work_echo(start + ms(50 * step as u64 + offset));
        assert_eq!(changed, step > 0 && frame != frames[step - 1]);
        expect_frame(&mut app, &mut terminal, frame);
    }
    // A long pause enters the current step directly, and resize retains it.
    assert!(app.tick_work_echo(start + ms(1457)));
    assert_eq!(app.work_echo.until_step(start + ms(1457)), Some(ms(43)));
    terminal.backend_mut().resize(8, 28);
    app.terminal_resized();
    assert!(!app.tick_work_echo(start + ms(1461)));
    assert!(paint(&mut app, &mut terminal).is_empty());
    assert_eq!(app.work_echo_wait(start + ms(1461)), None);
    assert!(
        !app.tick_work_echo(start + ms(1661)),
        "hidden Echo cannot request a redraw"
    );
    terminal.backend_mut().resize(54, 28);
    app.terminal_resized();
    assert!(!app.tick_work_echo(start + ms(1661)));
    expect_frame(&mut app, &mut terminal, frames[1]);
    assert_eq!(app.work_echo_wait(start + ms(1661)), Some(ms(39)));
    app.reduce_motion = true;
    assert!(app.tick_work_echo(start + ms(1680))); // resets phase
    assert_eq!(app.work_echo_wait(start + ms(1680)), None);
    assert!(paint(&mut app, &mut terminal).is_empty());
    app.reduce_motion = false;
    app.agents[1].status = RunStatus::WaitingInput;
    assert!(paint(&mut app, &mut terminal).is_empty());
    app.agents[1].status = RunStatus::Retrying;
    assert!(paint(&mut app, &mut terminal).is_empty());
    app.agents[1].status = RunStatus::Thinking;
    app.link.snapshot_inflight = true;
    assert!(paint(&mut app, &mut terminal).is_empty());
    app.link.snapshot_inflight = false;
    let (tx, rx) = mpsc::channel();
    app.link.feed = Some(rx);
    app.command_lane = sync::CommandLane::Owner;
    tx.send(Feed::Note(Notification::Lagged)).unwrap();
    app.drain_feed();
    assert!(app.link.connected);
    assert!(
        paint(&mut app, &mut terminal).is_empty(),
        "lag is not current evidence"
    );
    app.lost("Disconnected: test; reconnecting…".into());
    assert!(paint(&mut app, &mut terminal).is_empty());
}

#[test]
fn inbox_refresh_preserves_identity_across_reordering_and_resets_on_removal() {
    let mut app = app();
    let a = text_request("A", "agent-a");
    let b = text_request("B", "agent-b");
    app.inbox.requests = vec![a.clone(), b.clone()];
    app.open_inbox();
    app.key(code(CrosstermKeyCode::Enter));
    app.paste("draft for A");
    let draft = app.inbox.editor.text();
    app.inbox.requests = vec![b.clone(), a];
    app.clamp_inbox();
    assert_eq!(app.inbox.index, 1);
    assert_eq!(app.inbox.editor.text(), draft);
    app.inbox.requests = vec![b];
    app.clamp_inbox();
    assert_eq!(app.inbox.request, Some("B".into()));
    assert_eq!(app.inbox.editor.text(), "default-B");
    app.key(code(CrosstermKeyCode::Enter));
    assert!(
        app.pending.is_none(),
        "A disappeared; Enter must never answer B"
    );
    let rendered = screen(&mut app, 54, 28);
    assert!(
        rendered.contains("Request no longer open") && rendered.contains(&draft),
        "{rendered}"
    );
    app.key(code(CrosstermKeyCode::Esc));
    app.key(code(CrosstermKeyCode::Enter));
    app.key(KeyEvent::new_with_kind(
        CrosstermKeyCode::Enter,
        KeyModifiers::NONE,
        KeyEventKind::Release,
    ));
    app.key(code(CrosstermKeyCode::Enter));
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
fn inbox_custom_successor_never_overrides_a_manual_request_switch() {
    use demi_protocol::interaction::RequestBody;
    use demi_protocol::meta::DemiMeta;

    fn with_meta(mut request: InteractionRequest, meta: DemiMeta) -> InteractionRequest {
        let RequestBody::Elicitation(form) = &mut request.body else {
            unreachable!();
        };
        meta.write(&mut form.meta);
        request
    }

    for switch in [false, true] {
        let mut app = app();
        let choices = with_meta(
            request(
                "A",
                "agent-a",
                json!({"type":"string","enum":["Listed", "Custom"]}),
            ),
            DemiMeta {
                custom_answer_option: Some("Custom".into()),
                ..DemiMeta::default()
            },
        );
        let input = with_meta(
            request("custom", "agent-a", json!({"type":"string"})),
            DemiMeta {
                continues_request: Some(choices.id.clone()),
                ..DemiMeta::default()
            },
        );
        let unrelated = text_request("B", "agent-b");
        app.apply_snapshot(Ok(snapshot(vec![choices.clone(), unrelated.clone()])));
        app.open_inbox();
        app.key(code(CrosstermKeyCode::Enter));
        app.key(key('j'));
        app.key(code(CrosstermKeyCode::Enter));
        let Some(Work::Respond { id, revision, .. }) = app.pending.take() else {
            panic!("no response to the offered choice");
        };
        assert_eq!(id, choices.id);
        app.key(key(' '));
        assert!(
            app.leader.is_none(),
            "Space cannot arm a leader during the custom input handoff"
        );
        if switch {
            app.key(KeyEvent::new(CrosstermKeyCode::Right, KeyModifiers::ALT));
            type_text(&mut app, " unrelated draft");
        }
        // The successor can precede completion; it must be matched by ID,
        // not by list position or the fact that another form is also text.
        app.apply_snapshot(Ok(snapshot(vec![unrelated, input])));
        if !switch {
            assert!(app.inbox_editor_active() && app.inbox.editor.is_inserting());
            type_text(&mut app, "custom draft");
        }
        app.complete(Completion::Responded {
            agent: choices.agent_id.clone(),
            id,
            revision,
            result: Ok(()),
        });
        assert_eq!(app.focus, Focus::Inbox);
        let (expected, draft) = if switch {
            ("B", "default-B unrelated draft")
        } else {
            ("custom", "custom draft")
        };
        assert_eq!(app.inbox.request, Some(expected.into()));
        assert_eq!(app.inbox.editor.text(), draft);
        assert!(app.pending.is_none());
    }
}

#[test]
fn inbox_list_rows_render_request_messages() {
    let mut app = app();
    app.inbox.requests = vec![request(
        "A",
        "agent-a",
        json!({"type":"string","default":"unused form"}),
    )];
    let mut terminal = Terminal::new(TestBackend::new(80, 12)).unwrap();
    terminal
        .draw(|frame| {
            let area = frame.area();
            app.draw_inbox(frame, area);
        })
        .unwrap();

    let buffer = terminal.backend().buffer();
    let rendered = buffer_rows(buffer).join("\n");
    assert!(rendered.contains("question-A"), "{rendered}");
}

#[test]
fn inbox_same_id_snapshot_refreshes_form_without_resetting_selection_or_draft() {
    let mut app = app();
    let original = request(
        "same-id",
        "agent-a",
        json!({"type":"string","default":"initial default"}),
    );
    app.apply_snapshot(Ok(snapshot(vec![original.clone()])));
    app.open_inbox();
    app.key(code(CrosstermKeyCode::Enter));
    app.paste("unfinished draft");
    let request_id = app.inbox.request.clone();
    let draft = app.inbox.editor.text();
    let revision = app.inbox.revision;
    assert_eq!(
        app.selected_form().unwrap().initial_text.as_deref(),
        Some("initial default")
    );

    let changed = updated_request(
        &original,
        "updated question",
        json!({"type":"string","default":"updated default"}),
    );
    app.apply_snapshot(Ok(snapshot(vec![changed])));
    let form = app.selected_form().unwrap();
    assert_eq!(form.message, "updated question");
    assert_eq!(form.initial_text.as_deref(), Some("updated default"));
    assert_eq!(app.inbox.index, 0);
    assert_eq!(app.inbox.request, request_id);
    assert_eq!(app.inbox.editor.text(), draft);
    assert_ne!(
        app.inbox.revision, revision,
        "old receipt cannot clear the changed form"
    );
    app.key(code(CrosstermKeyCode::Enter));
    assert!(app.pending.is_none());
}

#[test]
fn inbox_same_id_changed_options_cannot_silently_retarget_an_answer() {
    let mut app = app();
    let original = request(
        "choice-id",
        "agent-a",
        json!({"type":"string","enum":["red","blue"]}),
    );
    app.apply_snapshot(Ok(snapshot(vec![original.clone()])));
    app.open_inbox();
    app.inbox.choice_index = 1;
    let revision = app.inbox.revision;

    let changed = updated_request(
        &original,
        "updated choices",
        json!({"type":"string","enum":["green","amber"]}),
    );
    app.apply_snapshot(Ok(snapshot(vec![changed])));
    let form = app.selected_form().unwrap();
    assert_eq!(form.message, "updated choices");
    assert_eq!(form.choices[1].label, "amber");
    assert_eq!(app.inbox.choice_index, 0);
    assert_ne!(app.inbox.revision, revision);

    app.answer_inbox(false);
    assert!(
        app.pending.is_none(),
        "first action only acknowledges changed schema"
    );
    app.key(code(CrosstermKeyCode::Enter));
    app.key(code(CrosstermKeyCode::Down));
    app.key(code(CrosstermKeyCode::Enter));
    let Some(Work::Respond { response, .. }) = app.pending else {
        panic!("no answer")
    };
    assert_eq!(
        serde_json::to_value(response).unwrap()["response"]["content"]["answer"],
        "amber"
    );
}

#[test]
fn interaction_close_and_row_removal_clear_the_selected_form() {
    let mut app = app();
    let original = text_request("same-id", "agent-a");
    app.inbox.requests = vec![original.clone()];
    app.open_inbox();
    assert!(app.selected_form().is_some());

    app.notify(closed("same-id", "agent-a", 2));
    assert!(app.inbox.requests.is_empty());
    assert!(app.selected_form().is_none());

    // A delayed open cannot revive the closed ID, even if the body differs.
    let mut reopened = updated_request(
        &original,
        "reopened question",
        json!({"type":"string","default":"reopened default"}),
    );
    app.notify(opened(reopened.clone(), 3));
    assert!(app.selected_form().is_none());
    reopened.id = "new-id".into();
    app.notify(opened(reopened, 4));
    let form = app.selected_form().unwrap();
    assert_eq!(form.message, "reopened question");
    assert_eq!(form.initial_text.as_deref(), Some("reopened default"));

    app.notify(Notification::RowRemoved(demi_protocol::daemon::IdParams {
        id: "agent-a".into(),
    }));
    assert!(app.inbox.requests.is_empty());
    assert!(app.selected_form().is_none());
}

#[test]
fn inbox_snapshot_and_pushes_clamp_selection_without_spurious_redraws() {
    let mut app = app();
    app.apply_snapshot(Ok(snapshot(vec![
        text_request("A", "agent-a"),
        text_request("B", "agent-b"),
    ])));
    app.open_inbox();
    app.key(code(CrosstermKeyCode::Enter));
    app.paste("draft for A");
    let draft = app.inbox.editor.text();
    app.dirty = false;
    app.apply_snapshot(Ok(snapshot(app.inbox.requests.clone())));
    assert!(!app.dirty, "an identical snapshot must not redraw");
    assert_eq!(app.inbox.editor.text(), draft);

    app.apply_snapshot(Ok(snapshot(vec![text_request("B", "agent-b")])));
    assert!(std::mem::take(&mut app.dirty));
    assert_eq!(app.inbox.request, Some("B".into()));
    assert_eq!(app.inbox.editor.text(), "default-B");
    app.paste(" draft for B");
    let draft = app.inbox.editor.text();
    let mut earlier = text_request("C", "agent-a");
    earlier.created_at = demi_protocol::ids::Timestamp(0);
    app.notify(opened(earlier.clone(), 1));
    assert!(std::mem::take(&mut app.dirty));
    assert_eq!(app.inbox.index, 1, "insertion preserves selected identity");
    assert_eq!(app.inbox.editor.text(), draft);
    app.notify(opened(earlier, 2));
    assert!(!app.dirty, "a duplicate open must not redraw");

    app.notify(closed("B", "agent-b", 3));
    assert!(std::mem::take(&mut app.dirty));
    assert_eq!(app.inbox.index, 0);
    assert_eq!(app.inbox.request, Some("C".into()));
    assert_eq!(app.inbox.editor.text(), "default-C");
    app.notify(closed("B", "agent-b", 4));
    assert!(!app.dirty, "a duplicate close must not redraw");

    app.notify(Notification::RowRemoved(demi_protocol::daemon::IdParams {
        id: "agent-a".into(),
    }));
    assert!(app.dirty);
    assert_eq!(app.inbox.index, 0);
    assert!(app.inbox.request.is_none());
    assert!(app.inbox.editor.text().is_empty());
}

#[test]
fn snapshot_request_accounting_replays_buffered_events_against_the_saved_baseline() {
    let mut app = app();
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
    app.link.feed = Some(feed);
    app.link.snapshot_inflight = true;
    notes
        .send(Feed::Note(opened(text_request("transient", "agent-b"), 1)))
        .unwrap();
    notes
        .send(Feed::Note(closed("transient", "agent-b", 2)))
        .unwrap();
    app.drain_feed();
    assert_eq!(app.link.snapshot_notifications.len(), 2);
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
    app.link.snapshot_inflight = true;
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
    let mut app = app();
    app.inbox.requests = vec![text_request("B", "agent-b")];
    app.open_inbox();
    app.key(code(CrosstermKeyCode::Enter));
    app.key(ctrl('c'));
    assert!(
        matches!(app.pending.take(), Some(Work::Interrupt { id, .. }) if id == AgentId::from("agent-b"))
    );
    app.command_lane = sync::CommandLane::Idle;
    let revision = app.inbox.revision;
    type_text(&mut app, "[]x");
    assert_eq!(app.inbox.editor.text(), "default-B[]x");
    assert_eq!(app.inbox.revision, revision + 3);
    assert_eq!(app.inbox.request, Some("B".into()));
    assert!(app.pending.is_none());
    app.key(ctrl('x'));
    let Some(Work::Respond {
        id,
        response,
        revision: sent_revision,
        ..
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

#[test]
fn partial_queue_receipts_restore_only_the_subset_and_keep_the_warning() {
    for interrupt in [false, true] {
        let mut app = app();
        app.editor.set_text("new draft");
        let id = "agent-a".into();
        let result = Ok(demi_protocol::daemon::InterruptResult {
            cleared: vec!["mine".into()],
            native_queue_warning: Some("one sender unknown".into()),
            held_queue_warning: None,
        });
        app.complete(if interrupt {
            Completion::Interrupted { id, result }
        } else {
            Completion::Dequeued { id, result }
        });
        assert_eq!(app.editor.text(), "mine\n\nnew draft");
        assert!(
            app.notice_text().contains("one sender unknown"),
            "{}",
            app.notice_text()
        );
        assert_eq!(app.issue_origins().count(), 1);
    }
}

fn fresh_queue_test_row(app: &App) -> AgentRow {
    let mut row = app.agents[0].clone();
    row.conversation = Some(demi_protocol::conversation::Conversation {
        generation: 1,
        first_launch: 2,
        launch: 2,
        turn: 1,
    });
    row.queued.clear();
    row.status = RunStatus::Idle;
    row
}

fn previous_queue_receipt() -> demi_protocol::daemon::InterruptResult {
    demi_protocol::daemon::InterruptResult {
        cleared: vec![
            format!(
                "prior queue start\n\n{}\nprior queue tail",
                "synthetic text ".repeat(80)
            ),
            "\tprior text with indentation".into(),
        ],
        native_queue_warning: Some("unattributed native entry was retained".into()),
        held_queue_warning: Some("registry removal not confirmed".into()),
    }
}

fn assert_previous_queue_issue(app: &mut App) {
    assert!(app.pending.is_none() && !app.mutation_pending());
    let narrow = screen(app, 54, 22);
    assert!(!narrow.contains("prior queue start"), "{narrow}");
    app.notice(message::Severity::Info, "Different outcome");
    app.open_issues();
    let clipboard = ArtifactClipboard::default();
    app.clipboard = Some(Box::new(clipboard.clone()));
    let shown = screen(app, 110, 24);
    assert!(
        shown.contains("Historical") && shown.contains("receipt"),
        "{shown}"
    );
    assert!(!shown.contains("Check:"), "{shown}");
    app.key(key('y'));
    let copies = clipboard.0.borrow();
    assert_eq!(copies.len(), 1);
    let copy = &copies[0];
    assert!(copy.contains("Conversation changed while"), "{copy}");
    assert!(
        copy.contains("was pending. Queue receipt kept locally; no draft changed."),
        "{copy}"
    );
    let receipt = previous_queue_receipt();
    assert!(copy.contains(&receipt.cleared[0]), "{copy}");
    assert!(copy.contains(r"\tprior text with indentation"), "{copy}");
    assert!(
        copy.contains(receipt.native_queue_warning.as_ref().unwrap()),
        "{copy}"
    );
    assert!(
        copy.contains("Receipt reports compaction input still held"),
        "{copy}"
    );
    assert!(
        copy.contains(receipt.held_queue_warning.as_ref().unwrap()),
        "{copy}"
    );
}

#[test]
fn stale_queue_command_receipts_keep_previous_text_out_of_drafts() {
    for interrupt in [false, true] {
        let (mut app, feed) = connected_app();
        let id = app.agents[0].id.clone();
        app.agents[0].role = Role::Director;
        app.agents[0].status = RunStatus::Tool;
        app.agents[0].queued = vec![
            serde_json::from_value(
                json!({"text":"old queue preview","followUp":true,"origin":"human"}),
            )
            .unwrap(),
        ];
        let (events, _calls) = mpsc::channel();
        let worker = Worker::start(FakeHost {
            events,
            subscribe_gate: None,
            send_gate: Default::default(),
            send_error: None,
        })
        .unwrap();
        app.focus = Focus::Input;
        app.key(if interrupt {
            ctrl('c')
        } else {
            KeyEvent::new(CrosstermKeyCode::Up, KeyModifiers::ALT)
        });
        app.pump(&worker);
        assert!(app.command_epoch.is_some());
        let timeout = std::time::Duration::from_secs(3);
        let dispatched = worker.replies.recv_timeout(timeout).unwrap();
        assert!(matches!(
            (interrupt, dispatched),
            (true, Completion::Interrupted { .. }) | (false, Completion::Dequeued { .. })
        ));
        // The locally addressed conversation changes while the command is
        // pending. The receipt does not identify the executing writer.
        feed.send(Feed::Note(Notification::Row(fresh_queue_test_row(&app))))
            .unwrap();
        app.drain_feed();
        app.editor.set_text("new General draft");
        if interrupt {
            app.selected = Some("agent-b".into());
            app.sync_editor_agent();
            app.editor.set_text("unrelated draft");
        }
        let revision = app.editor_revision;
        let result = Ok(previous_queue_receipt());
        app.complete(if interrupt {
            Completion::Interrupted {
                id: id.clone(),
                result,
            }
        } else {
            Completion::Dequeued {
                id: id.clone(),
                result,
            }
        });
        assert_eq!(app.conversation_generation(&id), 1);
        assert!(app.agents[0].queued.is_empty());
        assert_eq!(app.editor_revision, revision);
        if interrupt {
            assert_eq!(app.editor.text(), "unrelated draft");
            app.selected = Some(id);
            app.sync_editor_agent();
        }
        assert_eq!(app.editor.text(), "new General draft");
        assert_previous_queue_issue(&mut app);
    }
}

fn complete_previous_tree_interrupt(receipt: demi_protocol::daemon::InterruptResult) -> App {
    let (mut app, _feed) = connected_app();
    let id = app.agents[0].id.clone();
    app.agents[0].role = Role::Director;
    app.agents[0].status = RunStatus::Tool;
    let (events, _calls) = mpsc::channel();
    let worker = Worker::start(FakeHost {
        events,
        subscribe_gate: None,
        send_gate: Default::default(),
        send_error: None,
    })
    .unwrap();
    type_text(&mut app, " tx");
    screen(&mut app, 78, 18);
    app.key(code(CrosstermKeyCode::Enter));
    app.pump(&worker);
    assert!(app.tree_interrupt_pending(&id));
    let timeout = std::time::Duration::from_secs(3);
    let Receipt::TreeTarget { batch, .. } = worker.receipts.recv_timeout(timeout).unwrap() else {
        panic!("tree interrupt not dispatched");
    };
    app.notify(Notification::Row(fresh_queue_test_row(&app)));
    app.editor.set_text("new General draft");
    let revision = app.editor_revision;
    app.complete_receipt(Receipt::TreeTarget {
        batch,
        id,
        result: Ok(TreeReceipt::InterruptRequested(receipt)),
    });
    assert!(app.tree_run.is_none());
    assert_eq!(app.editor.text(), "new General draft");
    assert_eq!(app.editor_revision, revision);
    let notice = app.notice_text();
    assert!(notice.contains("1 of 1 requested, 0 skipped"), "{notice}");
    assert!(
        notice.contains("conversation changed while awaiting 1 receipt(s)"),
        "{notice}"
    );
    assert!(!notice.contains("returned to their drafts"), "{notice}");
    app
}

#[test]
fn stale_queue_tree_interrupt_receipt_keeps_previous_text_out_of_drafts() {
    let mut app = complete_previous_tree_interrupt(previous_queue_receipt());
    assert!(app.notice_text().contains("see Issues for queue details"));
    assert_previous_queue_issue(&mut app);
}

#[test]
fn stale_queue_tree_interrupt_without_returned_text_or_warnings_has_no_issues_hint() {
    let app = complete_previous_tree_interrupt(Default::default());
    assert_eq!(app.issue_origins().count(), 0);
    assert!(
        !app.notice_text().contains("see Issues"),
        "{}",
        app.notice_text()
    );
}

#[test]
fn interrupt_returns_cleared_queue_to_the_draft() {
    let mut app = app();
    app.complete(Completion::Interrupted {
        id: "agent-a".into(),
        result: Ok(demi_protocol::daemon::InterruptResult {
            cleared: vec!["first".into(), "second".into()],
            ..Default::default()
        }),
    });
    assert_eq!(app.editor.text(), "first\n\nsecond");
    app.editor.set_text("my draft\n");
    app.complete(Completion::Interrupted {
        id: "agent-a".into(),
        result: Ok(demi_protocol::daemon::InterruptResult {
            cleared: vec!["third".into()],
            ..Default::default()
        }),
    });
    assert_eq!(
        app.editor.text(),
        "third\n\nmy draft\n",
        "queued first, as in Pi"
    );
    assert!(
        app.notice_text().contains("1 queued message"),
        "{}",
        app.notice_text()
    );
    app.complete(Completion::Interrupted {
        id: "agent-a".into(),
        result: Ok(Default::default()),
    });
    assert_eq!(
        app.editor.text(),
        "third\n\nmy draft\n",
        "queued first, as in Pi"
    );
    app.editor.set_text("keep trailing spaces  ");
    app.complete(Completion::Interrupted {
        id: "agent-a".into(),
        result: Ok(demi_protocol::daemon::InterruptResult {
            cleared: vec!["fourth".into()],
            ..Default::default()
        }),
    });
    assert_eq!(app.editor.text(), "fourth\n\nkeep trailing spaces  ");
}

fn stash_key() -> KeyEvent {
    KeyEvent::new(
        CrosstermKeyCode::Char('s'),
        KeyModifiers::ALT | KeyModifiers::SHIFT,
    )
}

#[test]
fn prompt_stash_is_scoped_to_the_agent_even_through_undo_and_late_send() {
    let mut app = app();
    app.focus = Focus::Input;
    app.editor.set_text("unsent A\n");
    let before = app.editor_revision;
    app.key(stash_key());
    assert!(app.editor.text().is_empty());
    assert_eq!(app.editor_revision, before + 1);
    assert!(screen(&mut app, 110, 24).contains("● Stashed"));

    app.selected = Some("agent-b".into());
    app.key(code(CrosstermKeyCode::Esc));
    app.key(key('u'));
    assert!(app.editor.text().is_empty(), "undo must not reach agent A");
    assert!(!screen(&mut app, 110, 24).contains("● Stashed"));
    app.key(stash_key());
    assert_eq!(app.notice_text(), "Nothing to stash");

    app.key(key('i'));
    app.paste("draft B");
    app.key(stash_key());
    app.selected = Some("agent-a".into());
    app.key(stash_key());
    assert_eq!(app.editor.text(), "unsent A\n");
    assert!(app.editor.is_inserting());
    let key = app.register_send(&Submission::new(
        "agent-a".into(),
        "unsent A\n".into(),
        SendMode::Auto,
        before,
    ));
    app.complete_receipt(Receipt::Sent {
        id: "agent-a".into(),
        key,
        result: Ok(Disposition::Sent),
    });
    assert_eq!(app.editor.text(), "unsent A\n");
    assert!(!screen(&mut app, 110, 24).contains("● Stashed"));

    app.selected = Some("agent-b".into());
    app.key(stash_key());
    assert_eq!(app.editor.text(), "draft B");
    assert!(app.pending.is_none());
}

#[test]
fn switching_agents_drops_pending_editor_commands_before_refocus() {
    let mut app = app();
    app.focus = Focus::Input;
    app.editor.set_text("abc");
    app.key(code(CrosstermKeyCode::Esc));
    type_text(&mut app, "ggr");

    app.selected = Some("agent-b".into());
    app.sync_editor_agent();
    app.selected = Some("agent-a".into());
    app.sync_editor_agent();
    app.key(key('i'));
    assert_eq!(app.selected, Some("agent-a".into()));
    assert_eq!(
        app.editor.text(),
        "abc",
        "i must not finish a stale replacement"
    );
    assert!(app.editor.is_inserting());
}

#[test]
fn prompt_stash_does_not_act_in_other_panes_overlays_or_on_key_repeat() {
    let mut app = app();
    app.editor.set_text("compose");
    app.inbox.requests = vec![text_request("A", "agent-a")];
    app.open_inbox();
    app.key(stash_key());
    assert_eq!(app.inbox.editor.text(), "default-A");
    assert!(app.prompt_stashes.is_empty());

    app.focus = Focus::Directors;
    app.key(key(' '));
    app.key(stash_key());
    assert!(
        app.pending.is_none(),
        "must not route to a leader or stash action"
    );
    assert_eq!(leader_menu(&app), Some(LeaderMenu::Root));
    app.key(code(CrosstermKeyCode::Esc));

    app.focus = Focus::Input;
    app.help = true;
    app.key(stash_key());
    assert!(app.help);
    app.help = false;
    assert!(app.prompt_stashes.is_empty());
    assert_eq!(app.editor.text(), "compose");

    app.editor.set_text("   ");
    app.key(stash_key());
    assert_eq!(app.notice_text(), "Nothing to stash");
    assert_eq!(app.editor.text(), "   ");
    app.editor.set_text("compose");

    app.key(stash_key());
    let mut repeated = stash_key();
    repeated.kind = KeyEventKind::Repeat;
    app.key(repeated);
    assert!(app.editor.text().is_empty());
    app.key(stash_key());
    assert_eq!(app.editor.text(), "compose");
    assert!(app.pending.is_none());
}

#[test]
fn delayed_interrupt_queue_stays_with_origin_across_switch_and_enter() {
    let mut app = App {
        agents: vec![row("w1"), row("w2")],
        selected: Some("w1".into()),
        editor_agent: Some("w1".into()),
        link: LinkState {
            connected: true,
            ..LinkState::default()
        },
        ..App::default()
    };
    app.focus = Focus::Input;
    app.paste("draft for w1");
    app.key(ctrl('c'));
    assert!(
        matches!(app.pending.take(), Some(Work::Interrupt { id, .. }) if id == AgentId::from("w1"))
    );

    app.selected = Some("w2".into());
    app.sync_editor_agent();
    app.focus = Focus::Input;
    app.paste("draft for w2");

    app.complete(Completion::Interrupted {
        id: "w1".into(),
        result: Ok(demi_protocol::daemon::InterruptResult {
            cleared: vec!["queued for w1".into()],
            ..Default::default()
        }),
    });
    assert_eq!(app.editor.text(), "draft for w2");
    assert!(app.notice_text().contains("w1"), "{}", app.notice_text());
    assert!(
        app.pending.is_none(),
        "queue restoration must not auto-send"
    );

    app.key(code(CrosstermKeyCode::Enter));
    let Some(Work::Send(Submission { id, text, .. })) = app.pending.take() else {
        panic!("Enter did not send the current agent's draft")
    };
    assert_eq!(id, AgentId::from("w2"));
    assert_eq!(text, "draft for w2");

    app.selected = Some("w1".into());
    app.sync_editor_agent();
    assert_eq!(app.selected, Some("w1".into()));
    assert_eq!(app.editor.text(), "queued for w1\n\ndraft for w1");
}

#[test]
fn pushed_selection_change_keeps_late_send_and_queue_results_with_their_agent() {
    let mut app = app();
    app.editor.set_text("sent from a");
    let key = app.register_send(&Submission::new(
        "agent-a".into(),
        app.editor.text(),
        SendMode::Auto,
        app.editor_revision,
    ));
    app.notify(Notification::RowRemoved(demi_protocol::daemon::IdParams {
        id: "agent-a".into(),
    }));
    assert_eq!(app.selected, Some("agent-b".into()));
    assert_eq!(app.editor_agent, app.selected);
    assert_eq!(app.editor.text(), "");
    app.focus = Focus::Input;
    app.paste("draft for b");

    app.complete_receipt(Receipt::Sent {
        id: "agent-a".into(),
        key,
        result: Ok(Disposition::Sent),
    });
    assert_eq!(app.editor.text(), "draft for b");
    assert_eq!(app.drafts[&AgentId::from("agent-a")].editor.text(), "");
    app.complete(Completion::Interrupted {
        id: "agent-a".into(),
        result: Ok(demi_protocol::daemon::InterruptResult {
            cleared: vec!["queued for a".into()],
            ..Default::default()
        }),
    });
    assert_eq!(app.editor.text(), "draft for b");
    assert_eq!(
        app.drafts[&AgentId::from("agent-a")].editor.text(),
        "queued for a"
    );
}

#[test]
fn inbox_interrupt_queue_returns_to_the_request_agents_draft() {
    let mut app = app();
    app.inbox.requests = vec![text_request("B", "agent-b")];
    app.open_inbox();
    app.key(ctrl('c'));
    assert!(
        matches!(app.pending.take(), Some(Work::Interrupt { id, .. }) if id == AgentId::from("agent-b"))
    );

    app.complete(Completion::Interrupted {
        id: "agent-b".into(),
        result: Ok(demi_protocol::daemon::InterruptResult {
            cleared: vec!["queued for agent-b".into()],
            ..Default::default()
        }),
    });
    assert_eq!(app.editor.text(), "");
    assert!(
        app.notice_text().contains("agent-b"),
        "{}",
        app.notice_text()
    );

    app.selected = Some("agent-b".into());
    app.sync_editor_agent();
    assert_eq!(app.editor.text(), "queued for agent-b");
}

#[test]
fn inbox_choice_shortcuts_still_work_without_hints() {
    for (ch, action, answer) in [
        ('y', "accept", true),
        ('n', "accept", false),
        ('x', "cancel", false),
    ] {
        let mut app = app();
        app.inbox.requests = vec![request("A", "agent-a", json!({"type":"boolean"}))];
        app.open_inbox();
        app.key(code(CrosstermKeyCode::Enter));
        app.key(key(ch));
        let Some(Work::Respond { id, response, .. }) = app.pending.take() else {
            panic!("{ch} did not queue an answer");
        };
        assert_eq!(id, RequestId::from("A"));
        let response = &serde_json::to_value(response).unwrap()["response"];
        assert_eq!(response["action"], action);
        if action == "accept" {
            assert_eq!(response["content"]["answer"], answer);
        }
    }
}

#[test]
fn inbox_editor_pending_replace_consumes_question_mark_before_global_help() {
    let mut app = app();
    app.inbox.requests = vec![text_request("A", "agent-a")];
    app.open_inbox();
    app.key(code(CrosstermKeyCode::Enter));
    let revision = app.inbox.revision;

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

    assert!(!app.help);
    assert_eq!(app.focus, Focus::Inbox);
    assert!(app.inbox.detail_open);
    assert_eq!(app.inbox.editor.text(), "?efault-A");
    assert_eq!(app.inbox.revision, revision + 1);
    assert!(app.pending.is_none());
}

#[test]
fn inbox_answer_editor_can_replace_a_character_with_space() {
    let mut app = app();
    app.inbox.requests = vec![text_request("A", "agent-a")];
    app.open_inbox();
    app.key(code(CrosstermKeyCode::Enter));
    app.key(code(CrosstermKeyCode::Esc));
    for ch in ['g', 'h', 'r', ' '] {
        app.key(key(ch));
    }
    assert_eq!(app.inbox.editor.text(), " efault-A");
    assert!(app.leader.is_none());
    assert!(app.pending.is_none());
}

#[test]
fn repeat_only_arrows_match_press_in_insert_normal_select_and_pending_commands() {
    use CrosstermKeyCode::{Down, Esc, Left, Right, Up};
    for normal_prefix in [None, Some(""), Some("v"), Some("g"), Some("r")] {
        let mut pressed = app();
        let mut repeated = app();
        for app in [&mut pressed, &mut repeated] {
            app.focus = Focus::Input;
            app.editor = Editor::new("alpha\nbravo\ncharlie");
            if let Some(prefix) = normal_prefix {
                app.key(code(Esc));
                type_text(app, prefix);
            }
        }
        for arrow in [Left, Left, Up, Up, Right, Down] {
            pressed.key(code(arrow));
            repeated.key(repeat(arrow));
            assert_eq!(
                pressed.editor.cursor_offset(),
                repeated.editor.cursor_offset()
            );
            assert_eq!(pressed.editor.mode(), repeated.editor.mode());
            assert_eq!(pressed.editor.text(), repeated.editor.text());
            assert!(repeated.pending.is_none());
        }
    }
}

#[test]
fn input_navigation_uses_the_rendered_width_and_cursor_row() {
    let mut app = app();
    app.focus = Focus::Input;
    app.editor = Editor::new("abcdefghij");
    let mut terminal = Terminal::new(TestBackend::new(10, 20)).unwrap();

    // Draw installs the actual text width, the ten columns minus one cursor
    // cell. No left/right decoration consumes a draft column.
    terminal.draw(|frame| app.draw(frame)).unwrap();
    app.key(code(CrosstermKeyCode::Up));
    assert_eq!(app.editor.cursor_offset(), 1);

    terminal.draw(|frame| app.draw(frame)).unwrap();
    let cursor = terminal.backend_mut().get_cursor_position().unwrap();
    assert_eq!(cursor.x, app.hit_rects.input_rect.x + 1);
    assert_eq!(cursor.y, app.hit_rects.input_rect.y + 1);
}

#[test]
fn up_in_a_wrapped_draft_moves_a_visual_row_even_with_history() {
    let mut app = app();
    app.focus = Focus::Input;
    app.editor.set_text("sent");
    app.editor_revision += 1;
    app.key(code(CrosstermKeyCode::Enter));
    assert!(matches!(app.pending.take(), Some(Work::Send(_))));
    app.command_lane = sync::CommandLane::Idle;
    app.editor = Editor::new("abcdefghij");
    let mut terminal = Terminal::new(TestBackend::new(10, 20)).unwrap();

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
    app.key(code(CrosstermKeyCode::Enter));
    app.inbox.editor =
        Editor::new("abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789");
    let mut terminal = Terminal::new(TestBackend::new(40, 24)).unwrap();

    terminal.draw(|frame| app.draw(frame)).unwrap();
    let end = app.inbox.editor.text().len();
    app.key(code(CrosstermKeyCode::Up));
    assert!(
        app.inbox.editor.cursor_offset() < end,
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
            assert_eq!(app.editor.mode(), Mode::Normal);
            assert_eq!(app.focus, Focus::Input);
        }
        app.paste("%diINJECTED\r\n\u{1b}q");
        let pasted = "%diINJECTED\n\u{1b}q";
        assert_eq!(app.editor.text().replacen(pasted, "", 1), "PRIVATE DRAFT");
        assert!(!app.mutation_pending());
        assert!(!app.quit);
        app.inbox.requests = vec![text_request("A", "agent-a")];
        app.open_inbox();
        app.key(code(CrosstermKeyCode::Enter));
        app.paste("[]x\r\n");
        assert!(app.inbox.editor.text().ends_with("[]x\n"));
        assert!(!app.mutation_pending());
    }
}

#[test]
fn ignored_input_keys_fall_through_shared_host_routing() {
    let mut app = app();
    app.focus = Focus::Input;
    app.key(code(CrosstermKeyCode::Esc));
    app.key(key(' '));
    assert!(app.leader.is_some());
    app.key(key('i'));
    assert_eq!(app.focus, Focus::Inbox);
}

#[test]
fn agent_leader_uses_the_visible_recipient_and_never_the_hidden_chat() {
    for focus in [Focus::Directors, Focus::Transcript] {
        let mut app = app();
        app.focus = focus;
        app.selected = Some("agent-b".into());
        type_text(&mut app, " a");
        assert_eq!(leader_menu(&app), Some(LeaderMenu::Agent));
        assert!(app.key(key('a')).is_none());
        assert!(app.quit_confirmation.is_none());
        assert_eq!(
            app.action.as_ref().unwrap().request,
            Some(HostAction::Attach("agent-b".into()))
        );
        assert!(app.leader.is_none() && app.pending.is_none());
    }
    for focus in [Focus::Inbox, Focus::Board, Focus::Artifacts] {
        let mut app = app();
        app.focus = focus;
        app.inbox.requests = vec![request("A", "agent-a", json!({"type":"boolean"}))];
        app.selected = Some("agent-b".into());
        app.agents[1].status = RunStatus::Thinking;
        type_text(&mut app, " ax");
        assert_eq!(leader_menu(&app), Some(LeaderMenu::Root), "{focus:?}");
        type_text(&mut app, "ak");
        assert_eq!(leader_menu(&app), Some(LeaderMenu::Root), "{focus:?}");
        assert!(app.quit_confirmation.is_none() && app.pending.is_none());
    }
}

#[test]
fn pending_leader_ignores_nonpress_and_modified_keys_and_retires_shift_r() {
    let mut app = app();
    for kind in [KeyEventKind::Repeat, KeyEventKind::Release] {
        app.key(KeyEvent { kind, ..key(' ') });
        assert!(app.leader.is_none(), "Space {kind:?} cannot start a leader");
    }
    app.key(key(' '));
    for event in [
        KeyEvent {
            kind: KeyEventKind::Repeat,
            ..key('a')
        },
        KeyEvent {
            kind: KeyEventKind::Release,
            ..key('a')
        },
        ctrl('a'),
        KeyEvent::new(CrosstermKeyCode::Char('a'), KeyModifiers::ALT),
        KeyEvent::new(CrosstermKeyCode::Char('a'), KeyModifiers::SHIFT),
    ] {
        app.key(event);
        assert_eq!(leader_menu(&app), Some(LeaderMenu::Root), "{event:?}");
        assert!(app.pending.is_none() && !app.kill_armed());
    }
    app.key(key('a'));
    assert_eq!(leader_menu(&app), Some(LeaderMenu::Agent));
    for ch in ['a', 'x', 'p', 'k', 'd'] {
        for event in [
            repeat(CrosstermKeyCode::Char(ch)),
            KeyEvent {
                kind: KeyEventKind::Release,
                ..key(ch)
            },
            ctrl(ch),
            KeyEvent::new(CrosstermKeyCode::Char(ch), KeyModifiers::ALT),
            KeyEvent::new(
                CrosstermKeyCode::Char(ch.to_ascii_uppercase()),
                if ch == 'p' {
                    KeyModifiers::SHIFT | KeyModifiers::ALT
                } else {
                    KeyModifiers::SHIFT
                },
            ),
        ] {
            assert_eq!(app.key(event), None, "{event:?}");
            assert_eq!(leader_menu(&app), Some(LeaderMenu::Agent), "{event:?}");
            assert!(
                app.pending.is_none() && app.remove.is_none() && !app.kill_armed(),
                "{event:?}"
            );
        }
    }
    app.key(code(CrosstermKeyCode::Esc));
    assert!(app.leader.is_none());

    app.selected = None;
    app.agents[1].lifecycle = Lifecycle::Interrupted { reason: None };
    app.key(key(' '));
    app.key(KeyEvent::new(
        CrosstermKeyCode::Char('R'),
        KeyModifiers::SHIFT,
    ));
    assert_eq!(leader_menu(&app), Some(LeaderMenu::Root));
    assert!(app.pending.is_none());
    assert!(screen(&mut app, 54, 28).contains("No command for Space R"));
}

#[test]
fn named_peer_director_launch_uses_host_worker_and_focuses_the_created_root() {
    let mut app = app();
    type_text(&mut app, " gn");
    assert!(app.director_create.is_some());
    assert!(screen(&mut app, 100, 30).contains("Create peer director"));

    app.paste("  research  ");
    app.key(code(CrosstermKeyCode::Enter));
    assert!(matches!(
        app.pending,
        Some(Work::DirectorCreate { ref name, ref repo_keys }) if name == "research" && repo_keys.is_empty()
    ));
    assert!(app.mutation_pending());
    assert!(app.director_create.is_none());

    let (events, received) = mpsc::channel();
    let worker = Worker::start(FakeHost {
        events,
        subscribe_gate: None,
        send_gate: Default::default(),
        send_error: None,
    })
    .unwrap();
    app.pump(&worker);
    pump_until(&mut app, &worker, |app| !app.mutation_pending());

    assert_eq!(
        received.recv_timeout(Duration::from_secs(1)).unwrap(),
        "director_create"
    );
    assert_eq!(app.selected, Some("created-root".into()));
    assert_eq!(app.notice_text(), "Created director research");
    assert_eq!(app.agents[0].lifecycle, Lifecycle::Running);
    assert_eq!(app.agents[1].lifecycle, Lifecycle::Running);
}

#[test]
fn peer_director_launch_requires_a_name_and_cancel_is_local() {
    let mut app = app();
    type_text(&mut app, " gn");
    app.key(code(CrosstermKeyCode::Enter));
    assert!(app.director_create.is_some());
    assert!(app.pending.is_none());
    assert_eq!(
        app.director_create.as_ref().unwrap().issue,
        Some((
            message::Severity::Error,
            "A director name is required".into()
        ))
    );
    let text = screen(&mut app, 40, 12);
    assert!(text.contains("Error:"), "{text}");

    app.paste("temporary");
    assert!(app.director_create.as_ref().unwrap().issue.is_none());
    app.key(repeat(CrosstermKeyCode::Enter));
    assert!(app.director_create.is_some() && app.pending.is_none());
    app.key(code(CrosstermKeyCode::Esc));
    assert!(app.director_create.is_none());
    assert!(app.pending.is_none());
    assert_eq!(app.notice_text(), "Director creation cancelled");
}

#[test]
fn kill_confirmation_swallows_unadvertised_keys_and_paste() {
    let mut app = app();
    app.key(key(' '));
    app.key(key('a'));
    app.key(key('k'));
    screen(&mut app, 40, 12);
    for event in [
        key('Y'),
        ctrl('y'),
        KeyEvent::new(CrosstermKeyCode::Char('y'), KeyModifiers::SHIFT),
        KeyEvent {
            kind: KeyEventKind::Repeat,
            ..key('y')
        },
        repeat(CrosstermKeyCode::Enter),
        KeyEvent::new(CrosstermKeyCode::Enter, KeyModifiers::ALT),
        ctrl('c'),
    ] {
        app.key(event);
        assert!(app.pending.is_none() && app.kill_armed());
    }
    app.paste("y");
    assert!(app.pending.is_none() && app.kill_armed());
    app.key(code(CrosstermKeyCode::Esc));
    assert!(app.pending.is_none() && !app.kill_armed());
}

#[test]
fn leader_tree_without_a_valid_selection_fails_closed() {
    for selected in [None, Some("missing".into())] {
        let mut ui = app();
        ui.selected = selected;
        type_text(&mut ui, " trx");
        assert_eq!(leader_menu(&ui), Some(LeaderMenu::Root));
        assert!(ui.pending.is_none() && ui.quit_confirmation.is_none());
    }
}

#[test]
fn intervening_text_disarms_held_resume_and_owns_the_tail() {
    let mut app = app();
    app.focus = Focus::Input;
    app.key(code(CrosstermKeyCode::Esc));
    app.editor.set_text("keep this draft");
    app.agents[0].held = 1;
    app.agents[0].lifecycle = Lifecycle::Interrupted { reason: None };
    type_text(&mut app, " ar");
    let text = screen(&mut app, 54, 28);
    assert!(
        text.contains("r resume") && text.contains("Held by Demi: 1"),
        "{text}"
    );
    type_text(&mut app, "andom phrase");
    let text = screen(&mut app, 54, 28);
    assert!(
        text.contains("Review disarmed") && !text.contains("r resume"),
        "{text}"
    );
    app.key(key('r'));
    assert!(app.pending.is_none() && app.quit_confirmation.is_some());
    assert_eq!(app.editor.text(), "keep this draft");
    app.key(code(CrosstermKeyCode::Esc));
    type_text(&mut app, " ar");
    screen(&mut app, 54, 28);
    app.key(key('r'));
    assert!(
        matches!(app.pending, Some(Work::Resume(plan)) if plan.id().0 == "agent-a" && plan.writer_review.is_none())
    );
}

#[test]
fn lagged_registry_cannot_execute_agent_or_tree_chord() {
    for chord in [" a", " t"] {
        let (mut app, tx) = super::test_support::connected_app();
        app.agents[0].role = Role::Worker;
        type_text(&mut app, chord);
        screen(&mut app, 54, 28);
        tx.send(Feed::Note(Notification::Lagged)).unwrap();
        app.key(key(if chord == " a" { 'a' } else { 'p' }));
        assert!(app.action.is_none() && app.pending.is_none());
        assert!(screen(&mut app, 54, 28).contains("Context changed"));
        type_text(&mut app, " q");
        assert!(app.quit, "quitting does not require a registry");
    }
}

#[test]
fn tree_chord_will_not_admit_newly_eligible_or_reparented_members() {
    for drift in ["eligibility", "membership"] {
        let mut app = app();
        app.agents[1].status = RunStatus::Thinking;
        app.agents[1].parent_id = Some("agent-a".into());
        type_text(&mut app, " t");
        assert!(screen(&mut app, 54, 28).contains("Compact idle"));
        if drift == "eligibility" {
            app.agents[1].status = RunStatus::Idle;
        } else {
            app.agents[1].parent_id = None;
        }
        app.key(key('c'));
        assert!(app.leader.is_none() && app.quit_confirmation.is_none() && app.pending.is_none());
        assert!(app.notice_text().contains("command cancelled"));
    }
}

#[test]
fn attach_suffix_cannot_repeat_or_fall_through_into_the_composer() {
    let mut app = app();
    app.focus = Focus::Input;
    app.key(code(CrosstermKeyCode::Esc));
    app.editor.set_text("keep this draft");
    type_text(&mut app, " a");
    app.key(repeat(CrosstermKeyCode::Char('a')));
    assert!(app.action.is_none());
    app.key(key('a'));
    assert!(
        matches!(&app.action.as_ref().unwrap().request, Some(HostAction::Attach(id)) if id.0 == "agent-a")
    );
    assert!(app.quit_confirmation.is_none());
    app.key(repeat(CrosstermKeyCode::Char('a')));
    assert_eq!(app.editor.mode(), Mode::Normal);
    assert_eq!(app.editor.text(), "keep this draft");
    app.key(key('a'));
    assert_eq!(
        app.editor.mode(),
        Mode::Insert,
        "fresh editor presses still work"
    );
}

#[test]
fn held_input_does_not_bar_immediate_idle_park_or_compact() {
    let mut app = app();
    app.agents[0].held = 2;
    for (key_ch, action) in [('p', TreeOperation::Park), ('c', TreeOperation::Compact)] {
        app.key(key(' '));
        app.key(key('a'));
        app.key(key(key_ch));
        assert!(app.quit_confirmation.is_none());
        assert!(
            matches!(app.pending.take(), Some(Work::Tree(job)) if job.operation == action && job.root == AgentId::from("agent-a"))
        );
        assert_eq!(app.agents[0].held, 2, "neither action sends held input");
        app.clear_mutation_progress();
    }
}

#[test]
fn clipped_selected_compact_failure_keeps_one_issue_but_a_subtree_keeps_its_summary() {
    for (chord, error, count) in [
        (
            " ac",
            OperationError::Refused("deliberate refusal".into()),
            "1/1",
        ),
        (
            " ac",
            OperationError::Unconfirmed("deliberate lost receipt".into()),
            "1/1",
        ),
        (
            " tc",
            OperationError::Refused("deliberate batch refusal".into()),
            "1/2",
        ),
    ] {
        let (mut app, _feed) = connected_app();
        let (events, _rx) = mpsc::channel();
        let worker = Worker::start(FakeHost {
            events,
            subscribe_gate: None,
            send_gate: Default::default(),
            send_error: None,
        })
        .unwrap();
        app.agents[0].name = "Export validation".into();
        let subtree = chord == " tc";
        if subtree {
            app.agents
                .push(tree_agent("child", "Child", Some("agent-a")));
        }
        type_text(&mut app, chord);
        let Some(Work::Tree(job)) = app.pending.take() else {
            panic!("expected compact command");
        };
        app.dispatch_tree(&worker, job);
        if subtree {
            app.complete_receipt(Receipt::TreeTarget {
                batch: ReceiptId(app.next_receipt),
                id: "child".into(),
                result: Ok(TreeReceipt::Applied),
            });
        }
        app.complete_receipt(Receipt::TreeTarget {
            batch: ReceiptId(app.next_receipt),
            id: "agent-a".into(),
            result: Err(error),
        });
        let banner = screen(&mut app, 40, 22);
        assert!(
            banner.contains("Compact") && banner.contains('…'),
            "{banner}"
        );
        app.open_issues();
        let details = screen(&mut app, 40, 22);
        assert!(
            details.contains(count) && details.contains("deliberate"),
            "{chord} {banner}\n{details}"
        );
        if subtree {
            app.key(code(CrosstermKeyCode::Tab));
            let summary = screen(&mut app, 120, 22);
            assert!(
                summary.contains("2/2")
                    && summary.contains("1 of 2")
                    && summary.contains("1 refused")
                    && summary.contains("deliberate batch refusal"),
                "{summary}"
            );
        } else {
            assert!(app.notice_text().starts_with("Compact Export validation "));
        }
    }
}

#[test]
fn tree_resume_checks_held_input_on_all_and_only_eligible_members() {
    let mut app = app();
    let mut eligible = tree_agent("b", "eligible child", Some("agent-a"));
    eligible.lifecycle = Lifecycle::Interrupted { reason: None };
    eligible.held = 3;
    let mut ineligible = tree_agent("c", "parked child", Some("b"));
    ineligible.lifecycle = Lifecycle::Parked { auto: None };
    ineligible.held = 4;
    app.agents.extend([eligible, ineligible]);
    type_text(&mut app, " tr");
    app.key(key('r'));
    assert!(
        app.pending.is_none(),
        "unpainted accept cannot release held input"
    );
    let text = screen(&mut app, 40, 22);
    for cue in [
        "Resume tree at agent-a",
        "eligible child · 3 held",
        "r resume",
    ] {
        assert!(text.contains(cue), "{cue}: {text}");
    }
    assert!(!text.contains("parked child"));
    app.agents
        .iter_mut()
        .find(|row| row.id.0 == "b")
        .unwrap()
        .held = 2;
    app.key(key('r'));
    assert!(
        app.pending.is_none(),
        "new held inventory requires another chord"
    );
    app.key(code(CrosstermKeyCode::Esc));
    type_text(&mut app, " tr");
    screen(&mut app, 40, 22);
    app.key(key('r'));
    assert!(
        matches!(&app.pending, Some(Work::Tree(job)) if job.targets.len() == 1 && job.targets[0].0.0 == "b")
    );
    app.pending = None;
    app.clear_mutation_progress();
    app.agents
        .iter_mut()
        .find(|row| row.id.0 == "b")
        .unwrap()
        .held = 0;
    type_text(&mut app, " tr");
    assert!(
        app.quit_confirmation.is_none(),
        "ineligible held input doesn't require review"
    );
    assert!(
        matches!(&app.pending, Some(Work::Tree(job)) if job.targets.len() == 1 && job.targets[0].0.0 == "b")
    );
}

#[test]
fn agent_interrupt_is_immediate_once_for_the_addressed_turn() {
    let (mut app, _feed) = connected_app();
    app.agents[0] = fresh_queue_test_row(&app);
    app.agents[0].role = Role::Director;
    app.agents[0].status = RunStatus::Thinking;
    type_text(&mut app, "imy correction");
    app.key(code(CrosstermKeyCode::Esc));
    type_text(&mut app, " a");
    app.key(repeat(CrosstermKeyCode::Char('x')));
    assert!(app.pending.is_none());
    app.agents[0].status = RunStatus::Tool;
    app.key(key('x'));
    assert!(app.leader.is_none() && app.quit_confirmation.is_none());
    let work = app.pending.take().unwrap();
    assert!(matches!(
        &work,
        Work::Interrupt { id, conversation_generation: 1 } if id.0 == "agent-a"
    ));
    app.key(repeat(CrosstermKeyCode::Char('x')));
    assert!(app.pending.is_none());
    assert_eq!(app.editor.text(), "my correction");
    assert_eq!(app.editor.mode(), Mode::Normal);
    app.agents[0].last_settled_turn = Some(demi_protocol::agent::SettledTurnSummary {
        turn: 2,
        status: demi_protocol::delivery::TurnStatus::Done,
        report_outcome: None,
    });
    assert!(!app.allow_reviewed_dispatch(&work));
}

#[test]
fn agent_interrupt_rejects_unavailable_or_changed_targets() {
    for (lifecycle, status) in [
        (Lifecycle::Running, RunStatus::Idle),
        (Lifecycle::Running, RunStatus::Compacting),
        (Lifecycle::Attached, RunStatus::Thinking),
        (Lifecycle::Interrupted { reason: None }, RunStatus::Tool),
    ] {
        let mut app = app();
        app.agents[0].lifecycle = lifecycle;
        app.agents[0].status = status;
        type_text(&mut app, " ax");
        assert!(screen(&mut app, 54, 28).contains("Command unavailable here"));
        assert!(app.quit_confirmation.is_none() && app.pending.is_none());
    }

    let changes: [fn(&mut App); 4] = [
        |app| app.agents[0].status = RunStatus::Idle,
        |app| app.agents[0].conversation = fresh_queue_test_row(app).conversation,
        |app| app.selected = Some("agent-b".into()),
        |app| app.link.snapshot_inflight = true,
    ];
    for change in changes {
        let mut app = app();
        app.agents[0].status = RunStatus::Thinking;
        app.agents[1].status = RunStatus::Thinking;
        type_text(&mut app, " a");
        change(&mut app);
        app.key(key('x'));
        assert!(app.leader.is_none() && app.quit_confirmation.is_none() && app.pending.is_none());
    }
}

#[test]
fn interrupt_tree_confirmation_is_visible_fixed_and_never_retargets() {
    let mut app = app();
    app.link.state = Link::Up; // Keep the injected registry rows during the receipt waits.
    let mut root = tree_agent("agent-a", "selected lead", None);
    root.status = RunStatus::Tool;
    let mut child = tree_agent("child", "working child", Some("agent-a"));
    child.workspace_id = Some("other-workspace".into());
    child.status = RunStatus::Thinking;
    let mut grandchild = tree_agent("grandchild", "waiting grandchild", Some("child"));
    grandchild.open_requests = 1;
    grandchild.status = RunStatus::WaitingInput;
    let mut peer = tree_agent("agent-b", "peer", None);
    peer.role = Role::Director;
    peer.workspace_id = child.workspace_id.clone();
    peer.status = RunStatus::Tool;
    let mut compacting = tree_agent("compact", "compacting", Some("child"));
    compacting.status = RunStatus::Compacting;
    app.agents = vec![root, child, grandchild, peer, compacting];

    type_text(&mut app, " tx");
    app.key(code(CrosstermKeyCode::Enter));
    assert!(app.pending.is_none(), "unpainted confirmation ran");
    let narrow = screen(&mut app, 22, 6);
    assert!(!narrow.contains("Enter interrupt"));
    app.key(code(CrosstermKeyCode::Enter));
    assert!(app.pending.is_none(), "clipped confirmation ran");
    let painted = screen(&mut app, 78, 18);
    for line in [
        "Interrupt tree at selected lead",
        "3 candidate(s), 1 skipped",
        "Enter interrupt",
    ] {
        assert!(painted.contains(line), "{painted}");
    }
    app.selected = Some("agent-b".into());
    app.key(code(CrosstermKeyCode::Enter));
    assert!(
        app.quit_confirmation.is_none() && app.pending.is_none(),
        "selection drift retargeted the operation"
    );

    app.selected = Some("agent-a".into());
    type_text(&mut app, " tx");
    screen(&mut app, 78, 18);
    let mut late = tree_agent("late", "new child", Some("agent-a"));
    late.status = RunStatus::Tool;
    app.agents.push(late);
    app.key(code(CrosstermKeyCode::Enter));
    assert!(
        app.quit_confirmation.is_none() && app.pending.is_none(),
        "new membership must be reviewed"
    );
    app.agents.pop();
    type_text(&mut app, " tx");
    screen(&mut app, 78, 18);
    app.key(code(CrosstermKeyCode::Enter));
    assert!(matches!(&app.pending, Some(Work::Tree(job))
        if job.operation == TreeOperation::Interrupt && job.size == 4
            && job.targets.iter().map(|(id, _)| id.0.as_str()).eq(["agent-a", "child", "grandchild"])));

    let (events, _rx) = mpsc::channel();
    let worker = Worker::start(FakeHost {
        events,
        subscribe_gate: None,
        send_gate: Default::default(),
        send_error: None,
    })
    .unwrap();
    app.editor.set_text("lead draft");
    app.pump(&worker);
    app.selected = Some("agent-b".into());
    app.sync_editor_agent();
    app.editor.set_text("unrelated draft");
    app.complete_receipt(Receipt::TreeTarget {
        batch: ReceiptId(0),
        id: "child".into(),
        result: Ok(TreeReceipt::InterruptRequested(
            demi_protocol::daemon::InterruptResult {
                cleared: vec!["stale reply must not be restored".into()],
                ..Default::default()
            },
        )),
    });
    assert!(app.tree_interrupt_pending(&"child".into()));
    let work = |target: &str| {
        Work::Send(Submission::new(
            target.into(),
            "next input".into(),
            SendMode::Auto,
            0,
        ))
    };
    assert!(
        !app.queue(work("child")),
        "same-agent Send must not race a returned draft"
    );
    assert!(
        app.queue(work("agent-b")),
        "another chat's Send is available"
    );
    // The acceptance above only probes the queue; don't dispatch this Send.
    app.pending.take();
    app.clear_mutation_progress();
    pump_until(&mut app, &worker, |a| {
        !a.mutation_pending() && a.tree_run.is_none()
    });
    assert_eq!(app.editor.text(), "unrelated draft");
    assert!(
        app.notice_text()
            .contains("1 of 4 requested, 2 skipped, 0 refused, 1 not confirmed")
    );
    assert!(
        app.notice_text()
            .contains("queued message(s) returned to their drafts")
    );
    assert!(
        app.notice_text()
            .contains("unknown senders omitted for 1 agent"),
        "{}",
        app.notice_text()
    );
    assert!(
        app.message.open(),
        "the compact banner exposes a full receipt"
    );
    let receipt = screen(&mut app, 100, 24);
    for outcome in [
        "working child · interrupt requested",
        "compacting · skipped at selection",
        "waiting grandchild · not confirmed",
    ] {
        assert!(receipt.contains(outcome), "{receipt}");
    }
    app.message.close();
    app.selected = Some("child".into());
    app.sync_editor_agent();
    assert_eq!(app.editor.text(), "child's queued text");
    app.selected = Some("agent-a".into());
    app.sync_editor_agent();
    assert_eq!(app.editor.text(), "lead draft");
}

#[test]
fn leader_remaps_do_not_leave_old_aliases() {
    let mut app = app();
    for ch in ['o', 'e', 'r', 'n', 'k', 'd', 'B'] {
        type_text(&mut app, " ");
        app.key(key(ch));
        assert_eq!(leader_menu(&app), Some(LeaderMenu::Root), "{ch}");
        assert!(!app.help && !app.kill_armed() && app.pending.is_none() && app.remove.is_none());
        app.key(code(CrosstermKeyCode::Esc));
    }
    // The former artifact prefix opens the Agent menu, not Artifacts.
    type_text(&mut app, " a");
    assert_eq!(leader_menu(&app), Some(LeaderMenu::Agent));
    assert_eq!(app.focus, Focus::Transcript);
    assert!(app.pending.is_none());
    app.key(code(CrosstermKeyCode::Esc));
    type_text(&mut app, "vmqr");
    assert_eq!(app.focus, Focus::Transcript);
    assert!(!app.message.is_open() && app.quit_confirmation.is_none() && app.pending.is_none());
    app.key(key('?'));
    assert!(app.help, "bare ? still opens context help");
}

fn artifact_app() -> App {
    let mut app = app();
    app.authoritative_snapshot_received = true;
    app.link.state = Link::Up;
    app
}

fn artifact_ready(entries: &[(&str, Option<&str>)]) -> demi_protocol::artifact::ArtifactListResult {
    use demi_protocol::artifact::{ArtifactListResult, ArtifactReceipt, ArtifactStatus};

    ArtifactListResult {
        status: ArtifactStatus::Ready,
        catalog_url: Some("http://127.0.0.1:4873/i/catalog/".into()),
        receipts: entries
            .iter()
            .map(|(id, url)| ArtifactReceipt {
                creator: AgentId::from(*id),
                key: "report".into(),
                title: format!("Report for {id}"),
                entry: "index.html".into(),
                updated_at_ms: 0,
                url: url.map(str::to_owned),
                publication: None,
            })
            .collect(),
    }
}

#[derive(Default, Clone)]
struct ArtifactClipboard(std::rc::Rc<std::cell::RefCell<Vec<String>>>);

impl crate::clipboard::TextClipboard for ArtifactClipboard {
    fn set_text(&mut self, text: String) -> Result<(), String> {
        self.0.borrow_mut().push(text);
        Ok(())
    }
}

#[test]
fn artifacts_leader_filters_owner_list_to_selected_subtree_and_copies_exact_url() {
    let mut app = artifact_app();
    let clipboard = ArtifactClipboard::default();
    app.clipboard = Some(Box::new(clipboard.clone()));
    app.selected = Some("agent-b".into());
    let mut fake_director = tree_agent("fake-director", "fake director", Some("agent-b"));
    fake_director.role = Role::Director;
    app.agents = vec![
        row("agent-a"),
        tree_agent("agent-b", "selected", Some("agent-a")),
        tree_agent("child", "child", Some("agent-b")),
        tree_agent("grandchild", "leaf author", Some("child")),
        tree_agent("sibling", "leaf author", Some("agent-a")),
        tree_agent("orphan", "orphan", Some("unknown")),
        tree_agent("cyclic", "cyclic", Some("cyclic")),
        tree_agent("dup", "dup", Some("agent-b")),
        tree_agent("dup", "dup", Some("agent-a")),
        tree_agent("ambiguous", "ambiguous", Some("dup")),
        fake_director,
        tree_agent("director-child", "director child", Some("fake-director")),
        row("unrelated"),
    ];
    app.key(key(' '));
    app.key(KeyEvent::new(
        CrosstermKeyCode::Char('A'),
        KeyModifiers::SHIFT,
    ));
    assert!(screen(&mut app, 54, 28).contains("No command for Space A"));
    assert!(app.artifacts.take_due().is_none());
    app.key(code(CrosstermKeyCode::Esc));
    app.agents[1].workspace_project_lead = Some("agent-b".into());
    type_text(&mut app, " pa");
    let Some(Work::ArtifactsList(generation)) = app.artifacts.take_due() else {
        panic!("open requests an owner list");
    };
    assert!(app.artifacts.take_due().is_none());
    assert!(screen(&mut app, 80, 10).contains("Loading artifacts"));
    let url = "http://127.0.0.1:4873/r/item-grandchild/";
    app.complete(Completion::ArtifactsListed(
        generation,
        Ok(artifact_ready(&[
            ("unrelated", Some("http://outsider.invalid/r/")),
            ("agent-b", None),
            ("agent-a", None),
            ("grandchild", Some(url)),
            ("child", None),
            ("sibling", None),
            ("orphan", None),
            ("cyclic", None),
            ("dup", None),
            ("ambiguous", None),
            ("fake-director", None),
            ("director-child", None),
            ("unknown", None),
        ])),
    ));
    let display = screen(&mut app, 80, 12);
    assert!(display.contains("Artifacts · selected") && display.contains("1/3 · No URL"));
    for included in ["agent-b", "grandchild", "child"] {
        assert!(
            display.contains(&format!("Report for {included}")),
            "{display}"
        );
    }
    for excluded in [
        "agent-a",
        "sibling",
        "orphan",
        "cyclic",
        "dup",
        "ambiguous",
        "fake-director",
        "director-child",
        "unknown",
        "unrelated",
    ] {
        assert!(
            !display.contains(&format!("Report for {excluded}")),
            "{display}"
        );
    }
    assert!(
        display
            .lines()
            .any(|line| line.contains("Report for grandchild") && line.contains("[report]")),
        "{display}"
    );
    app.key(code(CrosstermKeyCode::Enter));
    assert!(clipboard.0.borrow().is_empty());
    app.key(code(CrosstermKeyCode::Down));
    let selected = screen(&mut app, 80, 7);
    assert!(
        selected
            .lines()
            .any(|line| line.starts_with("> ") && line.contains("Report for grandchild")),
        "{selected}"
    );
    app.key(key('y'));
    assert_eq!(&*clipboard.0.borrow(), &[url]);
    assert!(app.pending.is_none());
    assert!(app.artifacts.take_due().is_none());
}

#[test]
fn desk_boards_read_the_highlighted_lead_without_changing_general() {
    let mut app = nested_app();
    app.editor.set_text("General draft");
    type_text(&mut app, " w");
    app.key(code(CrosstermKeyCode::Down));
    screen(&mut app, 54, 28);
    type_text(&mut app, " ba");
    assert_eq!(app.focus, Focus::Board);
    assert_eq!(app.board.parent(), Some(&AgentId::from("worker-1")));
    assert_eq!(app.selected, Some("director".into()));
    assert_eq!(app.editor_agent, Some("director".into()));
    assert_eq!(app.editor.text(), "General draft");
    app.key(code(CrosstermKeyCode::Esc));
    assert!(app.desk_is_open());
    assert!(app.pending.is_none());
}

#[test]
fn artifacts_follow_the_exact_selected_branch_across_directors() {
    let mut app = artifact_app();
    let mut director_a = row("director-a");
    director_a.role = Role::Director;
    let mut director_b = row("director-b");
    director_b.role = Role::Director;
    app.agents = vec![
        director_a,
        tree_agent("lead-a", "Lead A", Some("director-a")),
        tree_agent("nested", "Nested", Some("lead-a")),
        tree_agent("leaf", "Leaf", Some("nested")),
        tree_agent("sibling", "Sibling project", Some("director-a")),
        director_b,
        tree_agent("lead-b", "Lead B", Some("director-b")),
    ];
    let creators = [
        "director-a",
        "lead-a",
        "nested",
        "leaf",
        "sibling",
        "director-b",
        "lead-b",
    ];
    let entries = creators.map(|id| (id, None));
    let cases: [(&str, &[&str]); 7] = [
        (
            "director-a",
            &["director-a", "lead-a", "nested", "leaf", "sibling"],
        ),
        ("lead-a", &["lead-a", "nested", "leaf"]),
        ("nested", &["nested", "leaf"]),
        ("leaf", &["leaf"]),
        ("sibling", &["sibling"]),
        ("director-b", &["director-b", "lead-b"]),
        ("lead-b", &["lead-b"]),
    ];
    app.select_director_thread(&"director-a".into());
    for (selected, expected) in cases {
        if selected == "director-b" {
            app.select_director_thread(&selected.into());
        } else if selected != "director-a" {
            app.selected = Some(selected.into());
        }
        assert_eq!(app.selected.as_ref(), Some(&selected.into()));
        app.open_artifacts();
        let Some(Work::ArtifactsList(generation)) = app.artifacts.take_due() else {
            panic!("missing owner list for {selected}");
        };
        app.complete(Completion::ArtifactsListed(
            generation,
            Ok(artifact_ready(&entries)),
        ));
        let display = screen(&mut app, 80, 14);
        assert!(
            display.contains(&format!("1/{} ·", expected.len())),
            "{selected}: {display}"
        );
        for creator in creators {
            assert_eq!(
                display.contains(&format!("Report for {creator}  [report]")),
                expected.contains(&creator),
                "{selected}: wrong visibility for {creator}\n{display}"
            );
        }
        app.close_artifacts();
    }
}

#[test]
fn artifacts_refresh_invalidates_inflight_receipts_and_close_ignores_late_replies() {
    use demi_protocol::artifact::{ArtifactListResult, ArtifactStatus};

    let mut app = artifact_app();
    app.agents[0].workspace_project_lead = Some("agent-a".into());
    type_text(&mut app, " pa");
    let Some(Work::ArtifactsList(first)) = app.artifacts.take_due() else {
        panic!()
    };
    app.key(ctrl('r'));
    let Some(Work::ArtifactsList(second)) = app.artifacts.take_due() else {
        panic!()
    };
    app.complete(Completion::ArtifactsListed(
        first,
        Err("stale failure".into()),
    ));
    assert!(screen(&mut app, 80, 10).contains("Loading artifacts"));
    app.complete(Completion::ArtifactsListed(
        second,
        Ok(ArtifactListResult {
            status: ArtifactStatus::Off,
            catalog_url: None,
            receipts: vec![],
        }),
    ));
    assert!(screen(&mut app, 80, 10).contains("Artifact hosting is off"));
    app.key(code(CrosstermKeyCode::Esc));
    app.complete(Completion::ArtifactsListed(
        second,
        Err("late failure".into()),
    ));
    assert_eq!(app.focus, Focus::Transcript);
    assert_eq!(app.selected, Some("agent-a".into()));
    assert!(app.artifacts.take_due().is_none());

    type_text(&mut app, " pa");
    let Some(Work::ArtifactsList(third)) = app.artifacts.take_due() else {
        panic!()
    };
    app.complete(Completion::ArtifactsListed(
        second,
        Ok(artifact_ready(&[(
            "agent-a",
            Some("http://owner.invalid/r/stale/"),
        )])),
    ));
    assert!(screen(&mut app, 80, 10).contains("Loading artifacts"));
    app.complete(Completion::ArtifactsListed(
        third,
        Err("List failed for now".into()),
    ));
    assert!(screen(&mut app, 80, 10).contains("Could not list artifacts: List failed for now"));
    assert!(app.artifacts.take_due().is_none());
}

#[test]
fn artifacts_use_only_exact_selected_id_for_unverified_lineage() {
    let mut app = artifact_app();
    app.agents[1].parent_id = Some("agent-a".into());
    app.agents
        .extend([row("duplicate-parent"), row("duplicate-parent")]);
    for parent in ["missing", "agent-a", "duplicate-parent"] {
        app.agents[0].parent_id = Some(parent.into());
        app.open_artifacts();
        let Some(Work::ArtifactsList(generation)) = app.artifacts.take_due() else {
            panic!();
        };
        app.complete(Completion::ArtifactsListed(
            generation,
            Ok(artifact_ready(&[("agent-a", None), ("agent-b", None)])),
        ));
        let display = screen(&mut app, 80, 10);
        assert!(display.contains("Report for agent-a"), "{parent}");
        assert!(!display.contains("Report for agent-b"), "{parent}");
        app.close_artifacts();
    }
    for selection in ["missing", "duplicate-parent"] {
        app.selected = Some(selection.into());
        app.open_artifacts();
        assert_eq!(
            app.notice_text(),
            "Could not verify the exact project artifact scope"
        );
        assert_eq!(app.focus, Focus::Transcript);
        assert!(app.artifacts.take_due().is_none());
    }
}

#[test]
fn artifacts_cannot_open_with_stale_tree() {
    for stale in ["no snapshot", "new snapshot", "disconnected"] {
        let mut app = artifact_app();
        match stale {
            "no snapshot" => app.authoritative_snapshot_received = false,
            "new snapshot" => app.link.snapshot_inflight = true,
            _ => app.link.connected = false,
        }
        app.open_artifacts();
        assert_eq!(app.notice_text(), "Artifact tree is not current; try again");
        assert_eq!(app.focus, Focus::Transcript);
        assert!(app.artifacts.take_due().is_none());
    }
}

#[test]
fn artifacts_never_copy_after_observed_topology_selection_or_link_loss() {
    for stale in ["reparent", "selection", "lagged", "disconnect", "backlog"] {
        let mut app = artifact_app();
        let clipboard = ArtifactClipboard::default();
        app.clipboard = Some(Box::new(clipboard.clone()));
        app.agents[1].parent_id = Some("agent-a".into());
        app.open_artifacts();
        let Some(Work::ArtifactsList(generation)) = app.artifacts.take_due() else {
            panic!();
        };
        let result = artifact_ready(&[("agent-b", Some("http://owner.invalid/r/leaf/"))]);
        app.complete(Completion::ArtifactsListed(generation, Ok(result.clone())));
        assert!(screen(&mut app, 80, 10).contains("Report for agent-b"));

        let (tx, rx) = mpsc::channel();
        app.link.feed = Some(rx);
        // Routine row updates do not unset a valid selection.
        let mut renamed = app.agents[1].clone();
        renamed.name = "renamed".into();
        app.notify(Notification::Row(renamed.clone()));
        assert_eq!(app.focus, Focus::Artifacts);
        match stale {
            "reparent" => {
                renamed.parent_id = None;
                tx.send(Feed::Note(Notification::Row(renamed))).unwrap();
            }
            "selection" => app.selected = Some("agent-b".into()),
            "lagged" => tx.send(Feed::Note(Notification::Lagged)).unwrap(),
            "backlog" => {
                for _ in 0..NOTES_PER_TURN {
                    tx.send(Feed::Note(Notification::Row(renamed.clone())))
                        .unwrap();
                }
                tx.send(Feed::Note(Notification::RowRemoved(
                    demi_protocol::daemon::IdParams { id: renamed.id },
                )))
                .unwrap();
            }
            _ => tx.send(Feed::Closed("socket closed".into())).unwrap(),
        }
        // The topology/connection update may only be queued at the key press.
        app.key(code(CrosstermKeyCode::Enter));
        app.complete(Completion::ArtifactsListed(generation, Ok(result)));
        assert!(clipboard.0.borrow().is_empty(), "{stale}");
        assert_eq!(app.focus, Focus::Transcript, "{stale}");
        assert!(!screen(&mut app, 80, 10).contains("Report for agent-b"));
        assert!(app.artifacts.take_due().is_none(), "{stale}");
    }
}

#[test]
fn leader_targeted_resume_and_park_keep_the_selected_subject() {
    for ch in ['r', 'p'] {
        let mut app = app();
        app.selected = Some("agent-b".into());
        if ch == 'r' {
            app.agents[1].lifecycle = Lifecycle::Interrupted { reason: None };
        }
        type_text(&mut app, " a");
        app.key(key(ch));
        assert!(app.quit_confirmation.is_none());
        match (ch, app.pending) {
            ('r', Some(Work::Resume(plan))) => {
                assert_eq!(plan.id().0, "agent-b");
                assert!(plan.writer_review.is_none());
            }
            ('p', Some(Work::Tree(job))) => {
                assert_eq!(job.operation, TreeOperation::Park);
                assert_eq!(job.targets, [("agent-b".into(), "agent-b".into())]);
            }
            _ => panic!("unexpected action for {ch}"),
        }
    }
}

#[test]
fn operations_wake_freezes_one_selected_id_and_is_case_sensitive() {
    {
        let event = key('w');
        let mut app = app();
        app.agents[1].lifecycle = Lifecycle::Parked { auto: None };
        app.agents[0].lifecycle = Lifecycle::Parked { auto: None };
        app.agents[0].parent_id = Some("agent-b".into());
        app.selected = Some("agent-b".into());
        app.key(key(' '));
        app.key(key('a'));
        app.key(event);
        app.selected = Some("agent-a".into());
        assert!(app.quit_confirmation.is_none());
        let Some(Work::Tree(job)) = app.pending else {
            panic!("{event:?} must queue the exact singleton, not Resume or Park");
        };
        assert_eq!(job.operation, TreeOperation::Unpark);
        assert_eq!(job.label(), "Wake agent-b");
        assert_eq!(job.targets, [("agent-b".into(), "agent-b".to_owned())]);
        assert_eq!(job.size, 1);
    }

    for submenu in [None, Some('o'), Some('t')] {
        let mut app = app();
        app.agents[0].lifecycle = Lifecycle::Parked { auto: None };
        app.key(key(' '));
        if let Some(ch) = submenu {
            app.key(key(ch));
        }
        app.key(key('P'));
        assert!(app.leader.as_ref().unwrap().hint.is_some());
        assert!(app.pending.is_none());
    }
}

#[test]
fn leader_owns_direct_shortcuts_until_cancelled_and_help_can_return_to_it() {
    let mut app = app();
    app.inbox.requests = vec![text_request("B", "agent-b")];
    app.open_inbox();
    app.key(key(' '));
    app.key(ctrl('c'));
    assert!(
        app.pending.is_none(),
        "the prefix owns an unbound Ctrl chord"
    );
    app.key(key('?'));
    assert!(app.help);
    app.key(key('x'));
    assert!(app.help && !app.kill_armed());
    app.key(key(' '));
    assert!(!app.help && leader_menu(&app) == Some(LeaderMenu::Root));
    app.key(key('?'));
    app.key(code(CrosstermKeyCode::Esc));
    assert!(!app.help && app.leader.is_none());
    app.key(ctrl('c'));
    assert!(
        matches!(app.pending, Some(Work::Interrupt { ref id, .. }) if id == &AgentId::from("agent-b"))
    );
}

#[test]
fn help_swallows_interrupt_and_dequeue_shortcuts() {
    let mut app = app();
    app.agents[0].queued = serde_json::from_value(json!([
        {"text": "queued draft", "origin": "human", "followUp": false}
    ]))
    .unwrap();
    app.key(key('?'));
    let alt_up = KeyEvent::new(CrosstermKeyCode::Up, KeyModifiers::ALT);
    app.key(ctrl('c'));
    app.key(alt_up);
    assert!(app.help && app.pending.is_none());
    app.key(code(CrosstermKeyCode::Esc));
    app.key(alt_up);
    assert!(matches!(app.pending, Some(Work::Dequeue(ref id)) if id == &AgentId::from("agent-a")));
}

#[test]
fn submenu_waits_without_timeout_and_backspace_returns_to_root() {
    let mut app = app();
    app.focus = Focus::Input;
    app.paste("chord draft");
    app.key(code(CrosstermKeyCode::Esc));
    type_text(&mut app, " a");
    app.tick_visual_deadlines(Instant::now() + Duration::from_secs(300));
    let text = screen(&mut app, 54, 28);
    assert!(
        text.contains("Space a · Agent") && text.contains("chord draft"),
        "{text}"
    );
    app.key(key('z'));
    assert!(screen(&mut app, 54, 28).contains("No command for a z"));
    app.key(code(CrosstermKeyCode::Backspace));
    assert_eq!(leader_menu(&app), Some(LeaderMenu::Root));
    app.key(code(CrosstermKeyCode::Esc));
    assert!(app.leader.is_none());

    assert_eq!(app.editor.text(), "chord draft");
}

#[test]
fn target_or_mode_drift_consumes_the_key_that_would_have_acted() {
    for drift in ["recipient", "mode", "lifecycle", "connection"] {
        let mut app = app();
        app.focus = Focus::Input;
        app.paste("keep draft");
        app.key(code(CrosstermKeyCode::Esc));
        type_text(&mut app, " a");
        match drift {
            "recipient" => app.selected = Some("agent-b".into()),
            "mode" => {
                app.editor.handle_key(key('i'));
            }
            "lifecycle" => app.agents[0].lifecycle = Lifecycle::Parked { auto: None },
            _ => app.link.connected = false,
        }
        let before = if drift == "recipient" {
            ""
        } else {
            "keep draft"
        };
        app.key(key('k'));
        assert_eq!(app.editor.text(), before, "{drift}");
        assert!(
            app.leader.is_none() && !app.kill_armed() && app.pending.is_none(),
            "{drift}"
        );
        assert!(app.notice_text().contains("Context changed"), "{drift}");
    }
}

#[test]
fn submenu_owns_paste_but_not_after_cancellation() {
    let mut app = app();
    app.focus = Focus::Input;
    app.key(code(CrosstermKeyCode::Esc));
    app.key(key(' '));
    app.key(key('a'));
    app.paste("not a draft");
    assert_eq!(leader_menu(&app), Some(LeaderMenu::Agent));
    assert!(app.editor.text().is_empty());
    app.key(code(CrosstermKeyCode::Esc));
    app.paste("a draft");
    assert_eq!(app.editor.text(), "a draft");
}

#[test]
fn only_a_valid_leader_action_closes_the_overlay() {
    {
        let mut app = app();
        app.key(key(' '));
        assert!(app.leader.is_some());
        assert!(screen(&mut app, 80, 24).contains("Leader"));
        app.key(key('i'));
        assert!(app.leader.is_none());
        assert!(!screen(&mut app, 80, 24).contains("Leader"));
        assert_eq!(app.focus, Focus::Inbox);
    }

    let mut invalid_app = app();
    invalid_app.key(key(' '));
    assert!(screen(&mut invalid_app, 80, 24).contains("Leader"));
    invalid_app.key(key('z'));
    assert_eq!(leader_menu(&invalid_app), Some(LeaderMenu::Root));
    assert!(screen(&mut invalid_app, 80, 24).contains("No command for Space z"));
    assert!(invalid_app.pending.is_none());
}

#[test]
fn escape_cancels_leader_and_still_reaches_the_focused_pane() {
    let mut app = app();
    let status = app.notice_text().to_owned();
    app.focus = Focus::Transcript;
    app.key(key(' '));
    assert!(app.leader.is_some());

    assert!(screen(&mut app, 80, 24).contains("Leader"));
    app.key(code(CrosstermKeyCode::Esc));

    assert!(app.leader.is_none());
    assert!(!screen(&mut app, 80, 24).contains("Leader"));
    assert_eq!(
        app.notice_text(),
        status,
        "cancellation preserves unrelated status"
    );
    assert_eq!(app.focus, Focus::Transcript, "Escape stays in transcript");
}

#[test]
fn nested_leader_renders_only_the_current_menu() {
    let mut app = app();
    app.key(key(' '));
    assert!(app.leader.is_some());

    let root = screen(&mut app, 80, 24);
    for label in [
        "Leader",
        "a  Agent",
        "b  Boards",
        "p  Project",
        "g  Directors",
        "w  Project desk",
    ] {
        assert!(root.contains(label), "missing {label}: {root}");
    }
    assert!(
        !root.contains("Attach") && !root.contains("Agent board"),
        "{root}"
    );

    app.key(key('a'));
    let operations = screen(&mut app, 80, 24);
    assert!(operations.contains("Space a · Agent"), "{operations}");
    for label in ["Attach", "x  Interrupt", "Park", "Wake", "Kill", "Delete"] {
        assert!(operations.contains(label), "missing {label}: {operations}");
    }
    assert!(
        !operations.contains("Boards") && !operations.contains("Agent board"),
        "{operations}"
    );
    assert!(app.key(key('a')).is_none());
    assert!(screen(&mut app, 80, 24).contains("Attach to agent-a: queued locally"));
    assert!(app.leader.is_none());
    assert!(!screen(&mut app, 80, 24).contains("Space a · Agent"));

    app.key(key(' '));
    app.key(key('b'));
    let boards = screen(&mut app, 80, 24);
    assert!(boards.contains("Space b · Boards"), "{boards}");
    assert!(
        boards.contains("Agent board") && boards.contains("Repo boards"),
        "{boards}"
    );
    assert!(
        !boards.contains("Attach to Pi") && !boards.contains("Delete"),
        "{boards}"
    );
    app.key(key('a'));
    assert_eq!(app.focus, Focus::Board);
    assert!(app.leader.is_none());
}

#[test]
fn clipped_root_leader_can_scroll_without_dispatching_or_starting_a_drag() {
    let mut app = app();
    app.key(key(' '));
    let initial = screen(&mut app, 28, 9);
    assert!(
        initial.contains("Project desk") && initial.contains("Directors"),
        "{initial}"
    );
    assert!(!initial.contains("Repo boards"));
    let area = app.hit_rects.leader;
    app.mouse(MouseEventKind::ScrollDown, area.x + 1, area.y + 2);
    let wheel_scroll = leader_scroll(&app);
    assert!(wheel_scroll > 0, "wheel scrolls the current menu");
    app.mouse(
        MouseEventKind::Down(crossterm::event::MouseButton::Left),
        area.x + 1,
        area.y + 2,
    );
    assert!(app.transcript_drag.is_none() && app.pending.is_none());
    app.key(code(CrosstermKeyCode::Up));
    assert_eq!(
        leader_scroll(&app),
        wheel_scroll - 1,
        "keyboard scroll works in the opposite direction"
    );
    for _ in 0..20 {
        app.key(repeat(CrosstermKeyCode::Down));
    }
    let end = screen(&mut app, 28, 9);
    assert!(
        end.contains("q  Quit TUI") && end.contains("t  Tree"),
        "{end}"
    );
    assert!(app.pending.is_none() && leader_menu(&app) == Some(LeaderMenu::Root));
    app.key(code(CrosstermKeyCode::Esc));
    assert!(app.leader.is_none());
    assert_eq!(leader_scroll(&app), 0);
}

#[test]
fn selected_option_40_and_selected_request_remain_visible_with_long_prompt_scroll() {
    let mut app = app();
    app.inbox.requests = (0..45).map(|i| request(&i.to_string(), "agent-a", json!({
        "type":"string", "enum": (0..45).map(|n| format!("option-{n:02}")).collect::<Vec<_>>()
    }))).collect();
    // Keep a prompt much taller than the viewport, independently of choices.
    let tall = (0..100)
        .map(|n| format!("prompt-{n:02}\n"))
        .collect::<String>();
    app.inbox.requests[0] = with_message(app.inbox.requests[0].clone(), &tall);
    app.open_inbox();
    app.key(code(CrosstermKeyCode::Enter));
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
    app.command_lane = sync::CommandLane::Idle;
    app.key(code(CrosstermKeyCode::Esc));
    for _ in 0..40 {
        app.key(key('j'));
    }
    let text = screen(&mut app, 110, 28);
    assert!(text.contains("question-40"), "{text}");
    assert!(app.inbox.scroll > 0);
}

#[test]
fn inbox_wheel_steps_list_but_browses_choices_without_retargeting_the_answer() {
    let mut app = app();
    app.inbox.requests = (0..24)
        .map(|i| {
            request(&i.to_string(), "agent-a", json!({
                "type":"string", "enum": (0..16).map(|n| format!("option-{n:02}")).collect::<Vec<_>>()
            }))
        })
        .collect();
    app.editor.set_text("separate chat draft");
    app.open_inbox();
    screen(&mut app, 36, 15);
    let list = app.hit_rects.inbox_list;
    app.mouse(MouseEventKind::ScrollDown, list.x, list.y - 1);
    assert_eq!(app.inbox.index, 0, "header separator is not the list");
    app.mouse(MouseEventKind::ScrollDown, list.x, list.y);
    assert_eq!(app.inbox.index, 1);
    assert!(!app.inbox.detail_open && app.pending.is_none());
    app.key(code(CrosstermKeyCode::Enter));
    assert!(!app.inbox.detail_open, "unpainted row cannot open");
    for _ in 1..16 {
        let list = app.hit_rects.inbox_list;
        app.mouse(MouseEventKind::ScrollDown, list.x, list.y);
        assert!(!app.inbox.detail_open && app.pending.is_none());
    }
    assert_eq!(app.inbox.index, 16);
    let rendered = screen(&mut app, 36, 15);
    assert!(app.inbox.scroll > 0 && rendered.contains("question-16"));
    assert!(!app.inbox.selection_hidden);
    app.key(code(CrosstermKeyCode::Enter));
    assert_eq!(app.inbox_detail_id(), Some(&"16".into()));
    screen(&mut app, 36, 15);
    let options = app.hit_rects.inbox_choices;
    app.mouse(MouseEventKind::ScrollDown, options.x, options.y);
    let rendered = screen(&mut app, 36, 15);
    assert!(rendered.contains("option-03") && !rendered.contains("option-00"));
    assert_eq!(app.inbox.choice_index, 0);
    assert_eq!(app.inbox.prompt_scroll, 0);
    assert_eq!(app.inbox_detail_id(), Some(&"16".into()));
    app.key(code(CrosstermKeyCode::Enter));
    assert!(
        app.pending.is_none(),
        "Enter first reveals the original answer"
    );
    assert!(screen(&mut app, 36, 15).contains("› 1. option-00"));
    app.key(code(CrosstermKeyCode::Down));
    assert!(screen(&mut app, 36, 15).contains("› 2. option-01"));
    app.key(code(CrosstermKeyCode::Esc));
    app.key(code(CrosstermKeyCode::Esc));
    assert_eq!(app.focus, Focus::Transcript);
    assert_eq!(app.editor.text(), "separate chat draft");
}

#[test]
fn transcript_ignores_page_keys_and_retains_row_scrolling() {
    let mut app = app();
    app.focus = Focus::Transcript;
    app.transcript.view.scroll = 10;
    app.transcript.previous_max = 20;
    for event in [
        code(CrosstermKeyCode::PageUp),
        code(CrosstermKeyCode::PageDown),
    ] {
        app.key(event);
        assert_eq!(app.transcript.view.scroll, 10);
    }
    app.key(key('j'));
    app.key(code(CrosstermKeyCode::Down));
    assert_eq!(app.transcript.view.scroll, 12);
    app.key(key('k'));
    app.key(code(CrosstermKeyCode::Up));
    assert_eq!(app.transcript.view.scroll, 10);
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
        link: LinkState {
            connected: true,
            ..LinkState::default()
        },
        ..App::default()
    }
}

#[test]
fn tab_visits_directors_projects_inbox_input_and_transcript_in_order() {
    let mut tui = nested_app();
    tui.inbox.requests = vec![text_request("request-1", "worker-1")];
    assert_eq!(tui.focus, Focus::Transcript, "chat is the initial focus");
    for focus in [
        Focus::Directors,
        Focus::Projects,
        Focus::Inbox,
        Focus::Input,
    ] {
        tui.key(code(CrosstermKeyCode::Tab));
        assert_eq!(tui.focus, focus);
    }
    tui.key(code(CrosstermKeyCode::Esc));
    assert!(
        !tui.editor.is_inserting(),
        "leave Insert before cycling focus"
    );
    tui.key(code(CrosstermKeyCode::Tab));
    assert_eq!(tui.focus, Focus::Transcript);

    let mut unrooted = app();
    unrooted.key(code(CrosstermKeyCode::Tab));
    assert_eq!(unrooted.focus, Focus::Projects, "workers remain reachable");
    unrooted.key(code(CrosstermKeyCode::Tab));
    assert_eq!(unrooted.focus, Focus::Input, "empty Inbox is skipped");

    let mut empty = App::default();
    empty.key(code(CrosstermKeyCode::Tab));
    assert_eq!(
        empty.focus,
        Focus::Input,
        "no agents means no chooser panes"
    );
}

#[test]
fn snapshot_loss_or_replacement_never_arms_the_fallback_draft() {
    for replaces_primary in [false, true] {
        let mut app = nested_app();
        let old: AgentId = if replaces_primary {
            "director"
        } else {
            "sub-1"
        }
        .into();
        let fallback: AgentId = if replaces_primary {
            "successor"
        } else {
            "director"
        }
        .into();
        if replaces_primary {
            let mut successor = row(&fallback.0);
            successor.role = Role::Director;
            app.agents.push(successor);
        }
        app.selected = Some(fallback.clone());
        app.sync_editor_agent();
        app.editor.set_text("Prior draft for the fallback");
        app.selected = Some(old.clone());
        app.sync_editor_agent();
        app.primary_director_id = Some("director".into());
        app.authoritative_snapshot_received = true;
        app.focus = Focus::Input;
        app.editor.set_text("Draft for the old recipient");
        screen(&mut app, 54, 28);

        // A missed push/lagged client learns about the change from a fresh list.
        let agents = app
            .agents
            .iter()
            .filter(|row| replaces_primary || row.id != old)
            .cloned()
            .collect();
        app.apply_snapshot(Ok(Snapshot {
            agents,
            primary_director_id: Some(fallback.clone()),
            ..Snapshot::default()
        }));

        assert_eq!(app.selected.as_ref(), Some(&fallback));
        assert_eq!(app.focus, Focus::Transcript);
        assert_eq!(app.editor.text(), "Prior draft for the fallback");
        assert_eq!(
            app.drafts[&old].editor.text(),
            "Draft for the old recipient"
        );
        app.key(code(CrosstermKeyCode::Enter));
        assert!(
            app.pending.is_none(),
            "Enter must not send the fallback draft"
        );
    }
}

#[test]
fn project_desk_orders_indented_deep_chats_without_stealing_the_draft() {
    let mut app = nested_app();
    app.selected = Some("sub-1".into());
    app.sync_editor_agent();
    app.editor.set_text("deep draft");
    app.inbox.requests = vec![text_request("request-1", "worker-1")];
    app.key(code(CrosstermKeyCode::Tab));
    assert_eq!(app.focus, Focus::Directors);
    app.key(code(CrosstermKeyCode::Tab));
    assert_eq!(app.focus, Focus::Projects);
    app.key(code(CrosstermKeyCode::Enter));

    for width in [40, 120] {
        let folded = screen(&mut app, width, 24);
        assert!(folded.contains("› ▸ worker-1"), "{width}: {folded}");
        assert!(!folded.contains("└ sub-1"), "{width}: {folded}");
        app.key(code(CrosstermKeyCode::Right));
        let expanded = screen(&mut app, width, 24);
        assert!(
            !expanded.contains("To sub-1")
                && !expanded.contains("Draft held · sub-1")
                && expanded.contains("sub-1 ✎"),
            "{width}: {expanded}"
        );
        let general = expanded
            .lines()
            .position(|line| line.trim_start().starts_with("General"))
            .unwrap();
        let lead = expanded
            .lines()
            .position(|line| line.contains("▾ worker-1"))
            .unwrap();
        let deep = expanded
            .lines()
            .position(|line| line.contains("└ sub-1"))
            .unwrap();
        assert!(general < lead && lead < deep, "{width}: {expanded}");
        app.key(code(CrosstermKeyCode::Left));
        let collapsed = screen(&mut app, width, 24);
        assert!(collapsed.contains("› ▸ worker-1"), "{width}: {collapsed}");
        assert!(!collapsed.contains("└ sub-1"), "{width}: {collapsed}");
        assert_eq!(app.editor_agent, Some("sub-1".into()));
    }

    app.key(code(CrosstermKeyCode::Esc));
    assert_eq!(
        app.focus,
        Focus::Projects,
        "Esc returns to the focused pill"
    );
    assert_eq!(app.editor.text(), "deep draft");
    app.key(code(CrosstermKeyCode::Enter));
    app.key(key('k'));
    screen(&mut app, 40, 24);
    app.key(code(CrosstermKeyCode::Enter));
    assert_eq!(
        app.selected,
        Some("director".into()),
        "General is the director"
    );
    assert_eq!(app.focus, Focus::Transcript);

    type_text(&mut app, " w");
    app.key(key('j'));
    app.key(code(CrosstermKeyCode::Right));
    app.key(key('j'));
    let deck = screen(&mut app, 40, 24);
    assert!(
        deck.lines()
            .any(|row| row.contains('›') && row.contains("└ sub-1")),
        "{deck}"
    );
    assert_eq!(
        app.selected,
        Some("director".into()),
        "project navigation never selects the recipient"
    );
    app.key(code(CrosstermKeyCode::Enter));
    assert_eq!(app.selected, Some("sub-1".into()));
    assert_eq!(app.editor_agent, Some("sub-1".into()));
    assert_eq!(app.focus, Focus::Transcript);
    assert_eq!(
        app.editor.text(),
        "deep draft",
        "deep draft follows its chat"
    );
    assert!(app.pending.is_none(), "Desk navigation never sends");
}

#[test]
fn director_chooser_wheel_moves_through_a_list_that_fits_and_only_confirms_on_enter() {
    let mut app = nested_app();
    let mut peer = row("peer-director");
    peer.role = Role::Director;
    app.agents.push(peer);
    app.editor.set_text("keep this draft");
    type_text(&mut app, " g");
    let before = screen(&mut app, 36, 15);
    let y = before
        .lines()
        .position(|line| line.contains("› director"))
        .unwrap() as u16;
    let x = 32;

    app.mouse(MouseEventKind::ScrollUp, x, y);
    assert_eq!(screen(&mut app, 36, 15), before);
    app.mouse(MouseEventKind::ScrollDown, x, y);
    let after = screen(&mut app, 36, 15);
    assert!(after.contains("› peer-director"), "{after}");
    app.mouse(MouseEventKind::ScrollDown, x, y);
    assert_eq!(screen(&mut app, 36, 15), after);
    assert_eq!(app.selected, Some("director".into()));
    assert_eq!(app.editor.text(), "keep this draft");
    assert!(app.directors_open() && app.pending.is_none());

    app.mouse(MouseEventKind::ScrollUp, x, y);
    assert_eq!(screen(&mut app, 36, 15), before);
    app.mouse(MouseEventKind::ScrollDown, x, y);
    app.key(code(CrosstermKeyCode::Enter));
    assert_eq!(app.selected, Some("peer-director".into()));
    assert!(!app.desk_is_open() && app.chat_header.detail.is_none() && app.pending.is_none());
}

#[test]
fn desk_mouse_requires_an_exact_painted_selection_to_open_an_unrooted_chat() {
    let mut app = nested_app();
    app.agents
        .push(tree_agent("solo-child", "solo-child", Some("solo")));
    type_text(&mut app, " w");
    let click = |app: &mut App, needle: &str| {
        let view = screen(app, 40, 24);
        let (y, line) = view
            .lines()
            .enumerate()
            .find(|(_, line)| line.contains(needle) && !line.contains("Unrooted"))
            .unwrap_or_else(|| panic!("missing {needle}: {view}"));
        let x = line[..line.find(needle).unwrap()].chars().count();
        for kind in [
            MouseEventKind::Down(MouseButton::Left),
            MouseEventKind::Up(MouseButton::Left),
        ] {
            app.mouse(kind, x as u16, y as u16);
        }
    };
    click(&mut app, "solo-child");
    assert!(app.desk_is_open());
    assert_eq!(app.selected, Some("director".into()));
    click(&mut app, "solo-child");
    assert_eq!(app.editor_agent, Some("solo-child".into()));
    assert!(!app.desk_is_open() && app.pending.is_none());
}

#[test]
fn directors_picker_switches_to_a_real_peer_without_sending_the_composer() {
    let mut app = nested_app();
    let mut peer = row("peer");
    peer.role = Role::Director;
    app.agents.push(peer);
    app.editor.set_text("director draft");
    app.key(code(CrosstermKeyCode::Tab));
    assert_eq!(app.focus, Focus::Directors);
    app.key(code(CrosstermKeyCode::Enter));
    app.key(key('j'));
    app.key(code(CrosstermKeyCode::Enter));
    assert_eq!(app.editor_agent, Some("peer".into()));
    assert_eq!(app.focus, Focus::Transcript);
    assert!(app.pending.is_none());
    assert_eq!(app.editor.text(), "", "the old recipient draft is not sent");
}

#[test]
fn a_real_child_named_general_is_distinct_from_the_general_entry() {
    let mut app = nested_app();
    app.agents[1].name = "General".into();
    type_text(&mut app, " w");
    let view = screen(&mut app, 40, 20);
    assert!(
        view.lines()
            .any(|line| line.contains("› General") && line.contains("director")),
        "{view}"
    );
    assert!(
        view.lines().any(|line| line.contains("▸ General")),
        "{view}"
    );
    app.key(key('j'));
    screen(&mut app, 40, 20);
    app.key(code(CrosstermKeyCode::Enter));
    assert_eq!(
        app.selected,
        Some("director".into()),
        "overview is not a recipient change"
    );
    screen(&mut app, 40, 20);
    type_text(&mut app, " pl");
    assert_eq!(app.editor_agent, Some("worker-1".into()));
    assert!(app.pending.is_none());
}

#[test]
fn desk_names_each_lead_and_renders_lifecycle_status_and_request_badges() {
    let mut app = nested_app();
    let cases = [
        (
            "busy-one",
            Lifecycle::Running,
            RunStatus::Thinking,
            "thinking",
        ),
        ("busy-two", Lifecycle::Running, RunStatus::Tool, "tool"),
        ("idle-one", Lifecycle::Running, RunStatus::Idle, "Idle"),
        (
            "parked-one",
            Lifecycle::Parked { auto: None },
            RunStatus::Idle,
            "parked",
        ),
        (
            "stopped-one",
            Lifecycle::Stopped(demi_protocol::agent::StopReason::User),
            RunStatus::Idle,
            "stopped",
        ),
        (
            "interrupted-one",
            Lifecycle::Interrupted { reason: None },
            RunStatus::Idle,
            "interrupted",
        ),
        (
            "failed-one",
            Lifecycle::Failed {
                message: String::new(),
            },
            RunStatus::Idle,
            "failed",
        ),
        (
            "waiting-one",
            Lifecycle::Running,
            RunStatus::WaitingInput,
            "waiting input",
        ),
    ];
    for (name, lifecycle, status, _) in &cases {
        let mut agent = tree_agent(name, name, Some("director"));
        agent.lifecycle = lifecycle.clone();
        agent.status = *status;
        app.agents.push(agent);
    }
    app.selected = Some("parked-one".into());
    app.sync_editor_agent();
    app.inbox.requests = vec![text_request("question", "parked-one")];
    type_text(&mut app, " w");

    for width in [48, 120] {
        let view = screen(&mut app, width, 40);
        for (name, _, _, status) in &cases {
            let row = view
                .lines()
                .skip(1)
                .find(|row| row.contains(name))
                .unwrap_or_else(|| panic!("missing {name}: {view}"));
            if *name == "parked-one" {
                assert!(row.contains('›') && row.contains("Inbox"), "{row}");
            } else {
                assert!(row.trim_end().ends_with(status), "{row}");
            }
        }
        assert_eq!(app.editor_agent, Some("parked-one".into()));
    }
}

#[test]
fn directors_header_pill_names_the_verified_root_not_the_recipient() {
    let mut app = nested_app();
    app.agents[0].name = "Root\u{001b}\u{202e}".into();
    let mut unrelated = row("another-director");
    unrelated.role = Role::Director;
    app.agents.insert(0, unrelated);
    app.agents
        .push(tree_agent("solo-child", "solo-child", Some("solo")));

    let root = r"Root\u{001b}\u{202e}";
    for (id, director, project, recipient) in [
        ("director", root, "General", root),
        ("worker-1", root, "worker-1", "worker-1"),
        ("sub-1", root, "worker-1", "sub-1"),
        ("solo-child", "Directors", "Desk", "solo-child"),
    ] {
        app.selected = Some(id.into());
        app.sync_editor_agent();
        let view = screen(&mut app, 120, 24);
        let header = view.lines().next().unwrap();
        assert!(
            header.starts_with(&format!(" {director} ▾   {project} ▾"))
                && view
                    .lines()
                    .nth(1)
                    .unwrap()
                    .starts_with(&format!("To {recipient}")),
            "{id}: {header}"
        );
        assert_eq!(app.editor_agent, Some(id.into()));
    }

    app.agents.retain(|row| row.role != Role::Director);
    let view = screen(&mut app, 120, 24);
    let header = view.lines().next().unwrap();
    assert!(
        header.starts_with(" Desk ▾") && view.lines().nth(1).unwrap().starts_with("To solo-child"),
        "{header}"
    );
}

#[test]
fn narrow_directors_header_pill_keeps_a_distinct_hit_target_and_stacked_address() {
    let mut app = nested_app();
    app.selected = Some("sub-1".into());
    app.sync_editor_agent();
    app.editor.set_text("worker draft");
    let view = screen(&mut app, 22, 24);
    let mut rows = view.lines();
    let controls = rows.next().unwrap();
    assert!(controls.matches('▾').count() == 2, "{view}");
    assert!(rows.next().unwrap().starts_with("To sub-1"), "{view}");

    // The last Directors cell is outside a pill sized for the recipient name.
    let arrows = controls
        .chars()
        .enumerate()
        .filter(|(_, ch)| *ch == '▾')
        .map(|(x, _)| x as u16);
    for (x, title) in arrows.zip(["Dir…ors", "Pro…esk"]) {
        app.mouse(
            MouseEventKind::Down(crossterm::event::MouseButton::Left),
            x,
            0,
        );
        let picker = screen(&mut app, 22, 24);
        assert!(picker.contains(title), "{picker}");
        app.key(code(CrosstermKeyCode::Esc));
        screen(&mut app, 22, 24);
        assert_eq!(app.selected, Some("sub-1".into()));
        assert_eq!(app.editor_agent, Some("sub-1".into()));
        assert_eq!(app.editor.text(), "worker draft");
    }
    assert!(app.pending.is_none());
}

#[test]
fn header_wraps_to_keep_the_model_visible_when_the_pills_fill_the_first_row() {
    let mut app = nested_app();
    app.agents[1].name = "implementation-01".into();
    app.selected = Some(app.agents[1].id.clone());
    app.agents[1].model = Some("provider/production-model:variant".into());
    app.agents[1].thinking = Some("high".into());
    let view = screen(&mut app, 40, 24);
    let mut rows = view.lines();
    assert!(rows.next().unwrap().matches('▾').count() == 2, "{view}");
    assert!(
        rows.next().unwrap().starts_with("To implementation-01"),
        "{view}"
    );
    assert!(rows.next().unwrap().contains(":high"), "{view}");
}

#[test]
fn header_pills_keep_order_and_exact_focus_colors_at_narrow_and_wide_widths() {
    let mut app = nested_app();
    app.sync_editor_agent();
    for width in [40, 120] {
        for (focus, underlined) in [(Focus::Directors, "director"), (Focus::Projects, "General")] {
            app.focus = focus;
            let mut terminal = Terminal::new(TestBackend::new(width, 24)).unwrap();
            terminal.draw(|frame| app.draw(frame)).unwrap();
            let buffer = terminal.backend().buffer();
            let locate = |needle: &str| {
                (0..buffer.area.height)
                    .find_map(|y| {
                        let line = row_text(buffer, y);
                        line.find(needle).map(|x| (y, x as u16))
                    })
                    .unwrap_or_else(|| {
                        panic!(
                            "{needle} at {width} columns: {}",
                            buffer_rows(buffer).join("\n")
                        )
                    })
            };
            let root = locate("director");
            let project = locate("General");
            let address = locate("To director");
            assert!(
                root < project && project < address,
                "{width}: {}",
                buffer_rows(buffer).join("\n")
            );

            let root_cell = &buffer[(root.1, root.0)];
            assert_eq!(root_cell.fg, Color::Cyan, "{width}");
            assert!(
                root_cell
                    .modifier
                    .contains(Modifier::BOLD | Modifier::REVERSED)
            );
            assert_eq!(
                root_cell.modifier.contains(Modifier::UNDERLINED),
                underlined == "director",
                "{width}: Directors focus underline"
            );

            let project_cell = &buffer[(project.1, project.0)];
            assert_eq!(project_cell.fg, Color::Rgb(40, 105, 131), "{width}");
            assert!(
                project_cell
                    .modifier
                    .contains(Modifier::BOLD | Modifier::REVERSED)
            );
            assert_eq!(
                project_cell.modifier.contains(Modifier::UNDERLINED),
                underlined == "General",
                "{width}: Projects focus underline"
            );
        }
    }
}

#[test]
fn deferred_native_panel_submission_cannot_be_overlapped_by_the_projects_pill() {
    let mut app = nested_app();
    app.focus = Focus::Input;
    app.editor.set_text("/inventory");
    app.key(code(CrosstermKeyCode::Enter));
    assert!(app.popup.deferred_slash.is_some());
    assert_eq!(app.editor.text(), "/inventory");

    app.focus = Focus::Projects;
    app.key(code(CrosstermKeyCode::Enter));

    assert_eq!(app.focus, Focus::Projects);
    assert!(
        !app.desk_is_open() && app.chat_header.detail.is_none(),
        "deferred command retains ownership"
    );
    assert_eq!(app.editor.text(), "/inventory");
    assert!(app.popup.deferred_slash.is_some());
}

#[test]
fn native_panel_keeps_owned_work_and_does_not_move_the_chat_cursor() {
    let mut app = app();
    app.focus = Focus::Input;
    app.editor.set_text("/short");
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal.draw(|frame| app.draw(frame)).unwrap();
    let chat_cursor = terminal.backend_mut().get_cursor_position().unwrap();

    app.begin_panel("agent-a".into(), "fixture", "");
    let Some(Work::OpenPanel { generation, .. }) = app.panel_work() else {
        panic!("native panel must queue its open work");
    };
    let reply: demi_protocol::panel::PanelReply = serde_json::from_value(json!({
        "kind":"view",
        "view":{"instance":"v","rev":1,"title":"Fixture","rows":[
            {"id":"x","label":"One","actions":[
                {"actionRef":"toggle","label":"Enable","key":"Z","direct":true}
            ],"details":[]}
        ],"actions":[]}
    }))
    .unwrap();
    app.panel_reply(generation, None, Ok(reply));

    terminal.draw(|frame| app.draw(frame)).unwrap();
    let filter_cursor = terminal.backend_mut().get_cursor_position().unwrap();
    assert_ne!(filter_cursor, chat_cursor);
    assert!(
        filter_cursor.y < app.hit_rects.input_rect.y,
        "the panel owns the cursor while open"
    );
    let mut short = Terminal::new(TestBackend::new(80, 9)).unwrap();
    short.draw(|frame| app.draw(frame)).unwrap();
    let short_cursor = short.backend_mut().get_cursor_position().unwrap();
    assert!(row_text(short.backend().buffer(), short_cursor.y).contains("Filter:"));
    assert!(short_cursor.y < app.hit_rects.input_rect.y);
    assert!(
        !buffer_rows(short.backend().buffer())
            .iter()
            .any(|row| row.starts_with("/tmp"))
    );

    app.key(code(CrosstermKeyCode::Enter));
    terminal.draw(|frame| app.draw(frame)).unwrap();
    app.key(key('Z'));
    assert!(matches!(
        app.panel_work(),
        Some(Work::Panel {
            call: demi_protocol::panel::PanelCall {
                op: demi_protocol::panel::PanelOp::Prepare { action_ref, .. },
                ..
            },
            ..
        }) if action_ref == "toggle"
    ));
    assert_eq!(app.editor.text(), "/short");
    assert!(app.pending.is_none(), "panel keys cannot send the draft");
    app.dismiss_panel();
    terminal.draw(|frame| app.draw(frame)).unwrap();
    assert_eq!(
        terminal.backend_mut().get_cursor_position().unwrap(),
        chat_cursor
    );
}

#[test]
fn transcript_is_borderless_with_one_cell_gutters_at_narrow_and_wide_widths() {
    for (width, height, offline) in [(120, 30, false), (60, 30, true)] {
        let mut app = app();
        app.focus = Focus::Transcript;
        app.link.state = Link::Up;
        app.link.connected = !offline;
        app.link.problem = offline.then(|| "Disconnected".into());
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| app.draw(frame)).unwrap();

        let header = app.chat_header.height().unwrap();
        let transcript_top = header + u16::from(offline);
        assert_eq!(
            app.hit_rects.transcript_inner,
            Rect::new(
                1,
                transcript_top,
                width - 2,
                app.hit_rects.transcript_inner.height
            ),
            "one-cell side insets under the worker header and link feedback ({width}x{height})"
        );
        if offline {
            assert!(
                row_text(terminal.backend().buffer(), header).contains("Offline · reconnecting")
            );
        }
        assert_eq!(app.hit_rects.input_rect.x, 0);
        assert_eq!(app.hit_rects.input_rect.width, width);
        assert_eq!(
            app.hit_rects.input_rect.y,
            app.hit_rects.transcript_inner.y + app.hit_rects.transcript_inner.height,
            "no empty row between transcript and input"
        );
        assert_eq!(
            app.hit_rects.input_rect.height, 2,
            "the top rule and a draft row remain"
        );

        let buffer = terminal.backend().buffer();
        for y in app.hit_rects.transcript_inner.y..app.hit_rects.input_rect.y {
            assert_eq!(buffer[(0, y)].symbol(), " ", "left gutter at row {y}");
            assert_eq!(
                buffer[(width - 1, y)].symbol(),
                " ",
                "right gutter at row {y}"
            );
        }
        let footer = row_text(buffer, height - 1);
        assert!(!footer.contains("TRANSCRIPT"), "focus label: {footer}");
    }
}

#[test]
fn transcript_mouse_and_keyboard_navigation_use_the_borderless_viewport() {
    use demi_render::model::{Item, ItemBody, Tool, ToolKind, ToolStatus};

    for (width, height) in [(120, 16), (60, 16)] {
        let mut app = app();
        app.focus = Focus::Transcript;
        app.transcript.agent = app.selected.clone();
        app.chat.all_activity = true;
        app.transcript.view = TranscriptView::new(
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
        let bottom = app.transcript.previous_max;
        assert!(bottom > 3, "fixture should scroll at {width}x{height}");
        let top = app.hit_rects.transcript_inner.y;
        let gutter_x = app.hit_rects.transcript_inner.x - 1;
        let content_x = app.hit_rects.transcript_inner.x;
        app.mouse(MouseEventKind::ScrollUp, gutter_x, top);
        assert_eq!(
            app.transcript.view.scroll, bottom,
            "gutter is not the viewport"
        );
        app.mouse(MouseEventKind::ScrollUp, content_x, top);
        assert_eq!(
            app.transcript.view.scroll,
            bottom - 3,
            "content wheel scrolls"
        );

        let first_visible = app.transcript.view.scroll as u64;
        app.mouse(
            MouseEventKind::Down(crossterm::event::MouseButton::Left),
            content_x,
            top,
        );
        assert_eq!(app.focus, Focus::Transcript);
        assert_eq!(
            app.transcript.view.focused, None,
            "a press must not reflow a possible drag"
        );
        app.mouse(
            MouseEventKind::Up(crossterm::event::MouseButton::Left),
            content_x,
            top,
        );
        assert_eq!(app.transcript.view.focused, Some(first_visible));
        assert!(app.transcript.view.expanded.contains(&first_visible));
        app.key(key('.'));
        assert_eq!(app.transcript.view.focused, Some(first_visible + 1));
        app.key(code(CrosstermKeyCode::Enter));
        assert!(app.transcript.view.expanded.contains(&(first_visible + 1)));
    }
}

#[test]
fn transcript_draw_reflows_before_clamping_and_keeps_tail_or_scrollback() {
    use demi_render::model::{Item, ItemBody};

    let mut app = app();
    app.focus = Focus::Transcript;
    app.transcript.view = TranscriptView::new(
        (0..8)
            .map(|id| Item {
                id,
                rev: 0,
                body: ItemBody::Assistant(format!("{}TAIL-{id}", "word ".repeat(50))),
            })
            .collect(),
    );
    assert!(screen(&mut app, 120, 16).contains("TAIL-7"));
    let wide_max = app.transcript.previous_max;
    assert!(wide_max > 1);
    assert_eq!(app.transcript.view.scroll, wide_max);

    assert!(screen(&mut app, 40, 16).contains("TAIL-7"));
    assert!(
        app.transcript.previous_max > wide_max,
        "narrow text reflows"
    );
    assert_eq!(app.transcript.view.scroll, app.transcript.previous_max);

    app.transcript.view.scroll = 1;
    assert!(!screen(&mut app, 120, 16).contains("TAIL-7"));
    assert_eq!(
        app.transcript.view.scroll, 1,
        "scrollback does not follow the tail"
    );
    assert!(screen(&mut app, 120, 100).contains("TAIL-7"));
    assert_eq!(app.transcript.previous_max, 0);
    assert_eq!(
        app.transcript.view.scroll, 0,
        "scrollback clamps to the new bounds"
    );
}

#[test]
fn inbox_layout_is_single_pane_at_narrow_and_wide_widths() {
    for width in [50, 120] {
        let mut app = app();
        app.inbox.requests = vec![text_request("A", "agent-a"), text_request("B", "agent-b")];
        app.open_inbox();

        let assert_edge_to_edge = |rendered: &str| {
            let (heading, body) = rendered.split_once('\n').unwrap();
            assert!(
                heading.trim_start().starts_with("Inbox") && heading.ends_with("2 open"),
                "{rendered}"
            );
            assert_eq!(heading.chars().count(), width as usize, "{rendered}");
            assert_eq!(body.lines().next().unwrap(), "─".repeat(width as usize));
            assert!(!body.contains(['┌', '┐', '└', '┘']), "{rendered}");
        };
        let list = screen(&mut app, width, 30);
        assert_edge_to_edge(&list);
        assert!(
            list.contains("question-A") && list.contains("question-B"),
            "{list}"
        );
        assert!(!list.contains("default-A"), "{list}");
        assert!(app.hit_rects.input_rect.is_empty());
        assert!(
            list.lines().last().unwrap().contains("Enter review"),
            "{list}"
        );

        app.key(key('j'));
        app.key(code(CrosstermKeyCode::Enter));
        let detail = screen(&mut app, width, 30);
        assert_edge_to_edge(&detail);
        assert!(
            detail.contains("From agent-b") && detail.contains("default-B"),
            "{detail}"
        );
        assert!(!detail.contains("question-A"), "{detail}");
        app.paste(" draft");
        app.key(code(CrosstermKeyCode::Esc));
        app.key(code(CrosstermKeyCode::Esc));
        assert_eq!(app.inbox.index, 1);
        assert!(!app.inbox.detail_open);
        app.notify(closed("A", "agent-a", 2));
        assert_eq!(app.inbox.index, 0);
        let revision = app.inbox.revision;
        app.key(key('j')); // Moving in a singleton list is a no-op.
        assert_eq!(app.inbox.revision, revision);
        app.key(code(CrosstermKeyCode::Enter));
        assert!(screen(&mut app, width, 30).contains("default-B draft"));
    }
}

#[test]
fn text_answer_requires_open_detail_before_editing_or_leaving_editor_mode() {
    for width in [60, 120] {
        let mut app = app();
        app.inbox.requests = vec![text_request("text", "agent-a")];
        app.open_inbox();
        screen(&mut app, width, 18);
        let draft = app.inbox.editor.text().to_owned();
        app.paste("PRIVATE CLIPBOARD");
        assert_eq!(
            app.inbox.editor.text(),
            draft,
            "list view has no hidden editing"
        );
        let revision = app.inbox.revision;
        app.inbox.prompt_scroll = 6;
        for event in [
            ctrl('x'),
            ctrl('g'),
            key('x'),
            key('['),
            key(']'),
            key('i'),
            code(CrosstermKeyCode::PageDown),
            code(CrosstermKeyCode::PageUp),
            code(CrosstermKeyCode::Left),
            code(CrosstermKeyCode::Right),
        ] {
            app.key(event);
            assert_eq!(app.inbox.editor.text(), draft, "{event:?}");
            assert_eq!(app.inbox.revision, revision, "{event:?}");
            assert_eq!(app.inbox.prompt_scroll, 6, "{event:?}");
            assert_eq!(app.focus, Focus::Inbox, "{event:?}");
            assert!(app.inbox.editor.is_inserting(), "{event:?}");
            assert!(!app.inbox.detail_open, "{event:?}");
            assert!(app.pending.is_none(), "{event:?}");
            assert!(app.leader.is_none(), "{event:?}");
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
        assert_eq!(app.inbox.editor.text(), format!("{draft}answer"));
        app.key(code(CrosstermKeyCode::Esc));
        assert!(
            app.inbox.detail_open,
            "first Esc retains Helix Insert→Normal"
        );
        assert_eq!(app.inbox.editor.mode(), Mode::Normal);
        app.key(code(CrosstermKeyCode::Esc));
        assert!(!app.inbox.detail_open, "second Esc returns to the list");
    }
}

#[test]
fn inbox_badge_is_static_and_not_duplicated() {
    let mut app = app();
    app.inbox.requests = vec![text_request("waiting", "agent-a")];
    app.link.state = Link::Up;
    for width in [30, 40, 54, 120] {
        let view = screen(&mut app, width, 22);
        assert_eq!(view.matches("◆ Inbox 1").count(), 1, "{view}");
        assert!(!view.contains("□0"), "{view}");
        assert!(!app.tick_work_echo(Instant::now()), "a request isn't work");
    }
}

#[test]
fn inbox_empty_and_choice_views_keep_common_help_and_escape_routing() {
    for detail in [false, true] {
        for requests in [
            vec![],
            vec![request("A", "agent-b", json!({"type":"boolean"}))],
        ] {
            let mut app = app();
            app.inbox.requests = requests;
            app.focus = Focus::Transcript;
            app.open_inbox();
            app.inbox.detail_open = detail;
            let revision = app.inbox.revision;
            app.key(key('?'));
            assert!(app.help);
            app.key(code(CrosstermKeyCode::Esc));
            assert!(!app.help, "the first Esc only closes help");
            assert_eq!(app.inbox.detail_open, detail);
            assert_eq!(app.focus, Focus::Inbox);
            app.key(code(CrosstermKeyCode::Esc));
            if detail {
                assert!(!app.inbox.detail_open);
                assert_eq!(app.focus, Focus::Inbox);
                app.key(code(CrosstermKeyCode::Esc));
            }
            assert_eq!(app.focus, Focus::Transcript);
            assert_eq!(app.inbox.revision, revision);
            assert!(app.pending.is_none());
        }
    }
}

#[test]
fn inbox_is_a_focusable_pane_and_participates_in_tab_cycle() {
    let mut app = app();
    app.inbox.requests = vec![request("A", "agent-a", json!({"type":"boolean"}))];
    app.key(key(' '));
    app.key(key('i'));
    assert_eq!(app.focus, Focus::Inbox, "space i opens Inbox");
    let rendered = screen(&mut app, 120, 30);
    assert!(rendered.contains("question-A"), "{rendered}");
    assert!(
        app.hit_rects.input_rect.is_empty(),
        "Inbox owns the viewport without an inactive chat composer"
    );

    app.key(code(CrosstermKeyCode::Tab));
    assert_eq!(app.focus, Focus::Input);
    app.key(code(CrosstermKeyCode::Esc));
    app.key(code(CrosstermKeyCode::Tab));
    assert_eq!(app.focus, Focus::Transcript);
    app.key(code(CrosstermKeyCode::Tab));
    assert_eq!(app.focus, Focus::Projects);
    app.key(code(CrosstermKeyCode::Tab));
    assert_eq!(app.focus, Focus::Inbox);
    app.key(code(CrosstermKeyCode::Esc));
    assert_eq!(
        app.focus,
        Focus::Projects,
        "Esc returns to the pane Tab entered it from"
    );
}

#[test]
fn tab_skips_unavailable_chooser_panes_and_empty_inbox() {
    let mut empty = App::default();
    empty.key(code(CrosstermKeyCode::Tab));
    assert_eq!(empty.focus, Focus::Input, "no agents: transcript → input");

    let mut tui = app();
    tui.key(code(CrosstermKeyCode::Tab));
    assert_eq!(tui.focus, Focus::Projects, "workers remain reachable");
    tui.inbox.requests = vec![request("A", "agent-a", json!({"type":"boolean"}))];
    tui.focus = Focus::Transcript;
    tui.key(code(CrosstermKeyCode::Tab));
    assert_eq!(tui.focus, Focus::Projects, "Projects precedes Inbox");
    tui.key(code(CrosstermKeyCode::Tab));
    assert_eq!(tui.focus, Focus::Inbox);
}

#[test]
fn answering_the_last_request_has_a_receipt_and_returns_to_the_prior_pane_on_escape() {
    let mut app = app();
    app.inbox.requests = vec![
        request("A", "agent-a", json!({"type":"boolean"})),
        request("B", "agent-b", json!({"type":"boolean"})),
    ];
    app.focus = Focus::Transcript;
    app.key(key(' '));
    app.key(key('i'));
    let revision = app.inbox.revision;
    app.complete(Completion::Responded {
        agent: "agent-a".into(),
        id: "A".into(),
        revision,
        result: Ok(()),
    });
    assert_eq!(app.focus, Focus::Inbox, "another request is still open");
    assert!(!app.open_request_by_id(&"A".into()));
    assert!(app.open_request_by_id(&"B".into()));
    let revision = app.inbox.revision;
    app.answer_inbox(false);
    app.pending.take();
    app.complete(Completion::Responded {
        agent: "agent-b".into(),
        id: "B".into(),
        revision,
        result: Ok(()),
    });
    assert!(screen(&mut app, 54, 28).contains("Answer accepted"));
    app.key(code(CrosstermKeyCode::Esc));
    assert_eq!(app.focus, Focus::Transcript);
}

#[test]
fn space_a_k_in_the_inbox_can_neither_arm_kill_nor_answer_the_form() {
    let mut app = app();
    app.inbox.requests = vec![request(
        "A",
        "agent-a",
        json!({"type":"string","enum":["red","blue"]}),
    )];
    app.key(key(' '));
    app.key(key('i'));
    app.key(code(CrosstermKeyCode::Enter));
    app.inbox.choice_index = 1;
    app.key(key(' '));
    assert!(app.leader.is_some(), "space starts the leader");
    app.key(key('a'));
    assert_eq!(leader_menu(&app), Some(LeaderMenu::Root));
    app.key(key('k'));
    assert!(app.pending.is_none(), "k must not move the choice");
    assert_eq!(app.inbox.choice_index, 1);
    assert!(
        !app.kill_armed(),
        "Inbox does not expose a hidden chat target"
    );
}

#[test]
fn i_puts_an_input_left_in_normal_mode_back_in_insert() {
    let mut app = app();
    app.key(key('i'));
    app.key(code(CrosstermKeyCode::Esc));
    assert_eq!(app.editor.mode(), Mode::Normal);
    app.focus = Focus::Projects;
    app.key(key('i'));
    assert_eq!(app.focus, Focus::Input);
    type_text(&mut app, "abc");
    assert_eq!(
        app.editor.text(),
        "abc",
        "no character is taken as a command"
    );
}

#[test]
fn editor_draw_uses_shared_theme_roles_and_the_callers_border() {
    let mut editor = Editor::new("palette");
    let mut terminal = Terminal::new(TestBackend::new(20, 4)).unwrap();
    terminal
        .draw(|frame| {
            editor::draw(&editor, frame.area(), frame.buffer_mut(), theme::OK);
        })
        .unwrap();
    let buffer = terminal.backend().buffer();
    assert_eq!(buffer[(0, 0)].fg, Color::Green);
    let insert_row = row_text(buffer, 3);
    let insert_at = insert_row[..insert_row.find("INSERT").unwrap()]
        .chars()
        .count() as u16;
    for x in insert_at..insert_at + 6 {
        assert!(buffer[(x, 3)].modifier.contains(Modifier::DIM));
    }

    assert_eq!(
        editor.handle_key(KeyEvent::new(CrosstermKeyCode::Esc, KeyModifiers::NONE)),
        Outcome::Handled
    );
    terminal
        .draw(|frame| {
            editor::draw(&editor, frame.area(), frame.buffer_mut(), theme::OK);
        })
        .unwrap();
    let buffer = terminal.backend().buffer();
    let normal_row = row_text(buffer, 3);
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
    app.focus = Focus::Transcript;
    let rendered = screen(&mut app, 100, 20);
    let footer = rendered.lines().last().unwrap();
    assert_eq!(footer.trim_end(), "? keys");
}

#[test]
fn wide_composer_help_shows_local_keys_without_other_panes() {
    let mut app = app();
    app.focus = Focus::Input;
    app.key(code(CrosstermKeyCode::Esc));
    app.key(key('?'));
    let rendered = screen(&mut app, 160, 40);
    for wanted in [
        "? · Composer",
        "Editor Select",
        "Alt+Enter",
        "Ctrl+g",
        "Complete / or @",
        "Stash / restore",
        "Esc back · Space commands",
    ] {
        assert!(rendered.contains(wanted), "{wanted}: {rendered}");
    }
    for omitted in [
        "Decline request",
        "Step through blocks",
        "Enter Insert",
        "Recall your queue",
        "Same stash",
        "Open commands",
        "Space c s",
        "Space v",
    ] {
        assert!(!rendered.contains(omitted), "{omitted}: {rendered}");
    }
    assert_eq!(rendered.matches("Space commands").count(), 1, "{rendered}");
}

#[test]
fn help_keeps_a_visible_cue_when_resized_below_the_popup_minimum() {
    let mut app = app();
    app.key(key('?'));
    assert!(screen(&mut app, 30, 15).contains("Space commands"));
    screen(&mut app, 40, 9);
    app.mouse(MouseEventKind::ScrollDown, 20, 4);
    assert_eq!(app.help_scroll, 1, "do not skip past the next shortcut");
    for (width, height) in [(7, 9), (4, 8), (2, 3), (40, 3), (40, 4)] {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| app.draw_current_help(frame, frame.area()))
            .unwrap();
        let text = buffer_rows(terminal.backend().buffer()).join("\n");
        assert!(text.contains('?'), "{width}x{height}: {text}");
        if width >= 3 {
            assert!(text.contains('┏'), "{width}x{height}: {text}");
        }
    }
    app.key(code(CrosstermKeyCode::Esc));
    assert!(!app.help);
}

#[test]
fn inbox_ignores_clicks_in_its_list_without_losing_keyboard_selection() {
    for width in [60, 120] {
        let mut app = app();
        app.inbox.requests = (0..25)
            .map(|n| text_request(&format!("{n:02}"), "agent-a"))
            .collect();
        app.open_inbox();
        let list = screen(&mut app, width, 16);
        app.mouse(
            MouseEventKind::Down(crossterm::event::MouseButton::Left),
            1,
            2,
        );
        assert_eq!(app.inbox.index, 0);
        assert_eq!(app.inbox.scroll, 0);
        assert_eq!(app.focus, Focus::Inbox);
        assert_eq!(screen(&mut app, width, 16), list);
        for _ in 0..24 {
            app.key(code(CrosstermKeyCode::Down));
        }
        assert_eq!(app.inbox.index, 24);
        assert!(screen(&mut app, width, 16).contains("question-24"));
        assert!(app.inbox.scroll > 0);

        assert!(app.hit_rects.input_rect.is_empty());
        app.mouse(
            MouseEventKind::Down(crossterm::event::MouseButton::Left),
            1,
            15,
        );
        assert_eq!(app.focus, Focus::Inbox, "no hidden composer target");
        assert_eq!(app.inbox.index, 24);
    }
}

#[test]
fn leader_and_contextual_help_keep_actions_visible_at_supported_sizes() {
    for (w, h) in [(40, 22), (40, 40), (54, 28), (80, 24), (120, 24)] {
        let mut app = nested_app();
        app.agents[0].name =
            "A deliberately very long director name that must not hide the shortcuts".into();
        app.key(key(' '));
        let text = screen(&mut app, w, h);
        for wanted in [
            "Space · Leader",
            "Project desk",
            "Directors",
            "Inbox",
            "Chat ›",
            "Project ›",
            "Tree ›",
            "Quit TUI",
            "Esc cancel",
        ] {
            assert!(text.contains(wanted), "{w}x{h} missing {wanted}: {text}");
        }
        assert!(
            !text.contains('┌') || !text.lines().any(|line| line.starts_with("┌ Space")),
            "{text}"
        );
        app.key(key('?'));
        let text = screen(&mut app, w, h);
        assert!(
            text.contains("? · Transcript") && text.contains("Step through blocks"),
            "{text}"
        );
        assert!(!text.contains("Choose an answer"), "{text}");
    }
}

fn popup_buffer(app: &mut App, width: u16, height: u16) -> ratatui::buffer::Buffer {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| app.draw(frame)).unwrap();
    terminal.backend().buffer().clone()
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
        app.commands.insert(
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
fn popup_hit_boundaries_keep_border_and_clipped_row_click_offsets_for_both_families() {
    let root = tempfile::tempdir().unwrap();
    for paths in [false, true] {
        for (width, height, area, start) in [
            (120, 29, Rect::new(0, 16, 120, 10), 2),
            (60, 19, Rect::new(0, 6, 60, 10), 2),
            (120, 13, Rect::new(0, 4, 120, 6), 6),
            (60, 13, Rect::new(0, 4, 60, 6), 6),
        ] {
            let mut clicks = if paths {
                vec![
                    (area.x + 2, area.y, None),
                    (area.x, area.y + 1, None),
                    (area.right() - 1, area.y + 2, None),
                    (area.x + 2, area.y + 1, Some(start)),
                    (area.x + 2, area.y + 2, Some(start + 1)),
                    (area.x + 2, area.bottom() - 2, Some(9)),
                    (area.x + 2, area.bottom() - 1, None),
                    (area.right(), area.y + 1, None),
                    (area.x + 2, area.y - 1, None),
                    (area.x + 2, area.bottom(), None),
                ]
            } else {
                vec![
                    (area.x + 2, area.y, Some(start)), // Slash keeps its historic border mapping.
                    (area.x, area.y + 1, Some(start)),
                    (area.right() - 1, area.y + 2, Some(start + 1)),
                    (area.x + 2, area.bottom() - 2, Some(9)),
                    (area.x + 2, area.bottom() - 1, None),
                    (area.right(), area.y + 1, None),
                    (area.x + 2, area.y - 1, None),
                    (area.x + 2, area.bottom(), None),
                ]
            };
            if area.x > 0 {
                clicks.push((area.x - 1, area.y + 1, None));
            }
            for (x, y, selected) in clicks {
                let mut app = overflowing_popup(root.path(), paths);
                app.popup.slash_index = 9;
                popup_buffer(&mut app, width, height);
                assert_eq!(app.hit_rects.slash_popup, Some((area, start)));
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
                    if paths {
                        // A path click chooses a row; acceptance requires that exact
                        // highlighted row to have been painted after the click.
                        popup_buffer(&mut app, width, height);
                    }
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
fn compact_completions_wheel_moves_the_visible_choice_without_scrolling_chat() {
    let root = tempfile::tempdir().unwrap();
    for paths in [false, true] {
        let mut app = overflowing_popup(root.path(), paths);
        let draft = app.editor.text();
        popup_buffer(&mut app, 38, 9);
        let (popup, _) = app.hit_rects.slash_popup.unwrap();
        assert_eq!(popup.height, 3, "one visible choice");
        app.mouse(MouseEventKind::ScrollUp, popup.x + 1, popup.y + 1);
        assert!(
            !app.popup.slash_chosen,
            "a wheel at the boundary isn't a choice"
        );
        for index in 1..=9 {
            app.mouse(MouseEventKind::ScrollDown, popup.x + 1, popup.y + 1);
            popup_buffer(&mut app, 38, 9);
            assert_eq!(app.popup.slash_index, index);
            assert_eq!(app.hit_rects.slash_popup.unwrap().1, index);
        }
        assert_eq!(app.transcript.view.scroll, 0);
        assert_eq!(app.editor.text(), draft);
        app.key(code(CrosstermKeyCode::Up));
        if paths {
            popup_buffer(&mut app, 38, 9);
        }
        app.key(code(CrosstermKeyCode::Tab));
        assert_eq!(app.editor.text(), if paths { "@c08 " } else { "/c08" });
        assert!(app.pending.is_none());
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
        app.commands.insert("agent-a".into(), many.clone());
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
fn slash_loading_popup_preserves_an_unrelated_notice() {
    for (width, height) in [(120, 30), (60, 20)] {
        let mut app = app();
        app.focus = Focus::Input;
        app.editor.set_text("/command");
        app.notice(message::Severity::Info, "previous status");

        // Drawing the popup and asking for completion leave the banner alone.
        screen(&mut app, width, height);
        assert_eq!(app.notice_text(), "previous status");

        app.key(code(CrosstermKeyCode::Tab));
        assert!(app.commands_due);
        assert_eq!(app.notice_text(), "previous status");

        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| app.draw(frame)).unwrap();
        let buffer = terminal.backend().buffer();
        let (popup, _) = app.hit_rects.slash_popup.expect("loading popup drawn");
        let popup_row: String = (popup.x + 1..popup.x + popup.width - 1)
            .map(|x| buffer[(x, popup.y + 1)].symbol())
            .collect();
        assert_eq!(popup_row.trim(), "Loading slash commands…");
        let footer = row_text(buffer, height - 1);
        assert!(
            footer.contains("INSERT") && !footer.contains("Space commands"),
            "{footer}"
        );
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

fn pump_until(app: &mut App, worker: &Worker, predicate: impl Fn(&App) -> bool) {
    let end = Instant::now() + Duration::from_secs(3);
    while !predicate(app) {
        app.pump(worker);
        assert!(
            Instant::now() < end,
            "host did not complete: {}",
            app.notice_text()
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn board_shortcut_and_keys_never_fall_through_to_message_or_interrupt_actions() {
    let mut app = app();
    app.key(key(' '));
    app.key(key('b'));
    app.key(key('a'));
    assert_eq!(app.focus, Focus::Board);
    assert!(app.board.is_open());
    assert!(app.board.take_due().is_some());

    app.key(ctrl('c'));
    app.key(key('r'));
    app.key(key('x'));
    app.paste("not a message");
    assert!(app.pending.is_none());
    assert!(app.editor.text().is_empty());
    assert_eq!(app.focus, Focus::Board);

    app.key(code(CrosstermKeyCode::Esc));
    assert_eq!(app.focus, Focus::Transcript);
    assert!(!app.board.is_open());
}

#[test]
fn send_queued_during_subscribe_does_not_dispatch_before_snapshot_or_replay() {
    let (events, rx) = mpsc::channel();
    let (release_subscribe, subscribe_gate) = mpsc::channel();
    let worker = Worker::start(FakeHost {
        events,
        subscribe_gate: Some(subscribe_gate),
        send_gate: Default::default(),
        send_error: None,
    })
    .unwrap();
    let mut app = app();
    app.pump(&worker);
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(1)).unwrap(),
        "subscribe"
    );
    app.focus = Focus::Input;
    app.paste("original");
    app.key(code(CrosstermKeyCode::Enter));
    assert!(app.mutation_pending());
    release_subscribe.send(()).unwrap();
    pump_until(&mut app, &worker, |a| a.pending.is_none());
    assert!(app.notice_text().contains("not attempted"));
    assert!(app.send_wait.is_none());
    pump_until(&mut app, &worker, App::telemetry_current);
    assert_eq!(app.editor.text(), "original");
    assert!(!rx.try_iter().any(|e| e == "send"));

    app.key(code(CrosstermKeyCode::Enter));
    pump_until(&mut app, &worker, |a| !a.mutation_pending());
    assert!(app.editor.text().is_empty());
    assert_eq!(rx.try_iter().filter(|e| *e == "send").count(), 1);
}

#[test]
fn only_confirmed_exact_draft_is_cleared_and_failures_are_not_retried() {
    for error in [
        None,
        Some(OperationError::NotAttempted("worker unavailable".into())),
        Some(OperationError::Refused("definite refusal".into())),
        Some(OperationError::Unconfirmed(
            "ambiguous transport failure".into(),
        )),
    ] {
        let (events, rx) = mpsc::channel();
        let worker = Worker::start(FakeHost {
            events,
            subscribe_gate: None,
            send_gate: Default::default(),
            send_error: error.clone(),
        })
        .unwrap();
        let (mut app, _feed) = connected_app();
        app.focus = Focus::Input;
        app.paste("draft");
        app.key(code(CrosstermKeyCode::Enter));
        pump_until(&mut app, &worker, |a| !a.mutation_pending());
        assert_eq!(
            app.editor.text(),
            if error.is_some() { "draft" } else { "" }
        );
        assert_eq!(
            app.issue_origins().next().cloned(),
            matches!(error, Some(OperationError::Unconfirmed(_)))
                .then(|| message::RecoveryOrigin::Send("agent-a".into())),
        );
        if matches!(error, Some(OperationError::Refused(_))) {
            assert!(app.notice_text().contains("refused: definite refusal"));
        }
        for _ in 0..20 {
            app.pump(&worker);
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(rx.try_iter().filter(|e| *e == "send").count(), 1);
    }
}

#[test]
fn wrong_send_receipt_cannot_consume_a_draft_or_release_another_send() {
    let (events, rx) = mpsc::channel();
    let (release_send, send_gate) = mpsc::channel();
    let worker = Worker::start(FakeHost {
        events,
        subscribe_gate: None,
        send_gate: FakeReceiptGate::new(std::sync::Mutex::new(Some(send_gate))),
        send_error: None,
    })
    .unwrap();
    let (mut app, _feed) = connected_app();
    app.focus = Focus::Input;
    app.paste("agent A draft");
    let revision = app.editor_revision;
    app.key(code(CrosstermKeyCode::Enter));
    app.pump(&worker);
    assert_eq!(rx.recv_timeout(Duration::from_secs(1)).unwrap(), "send");
    app.selected = Some("agent-b".into());
    app.sync_editor_agent();
    app.paste("agent B draft");
    let key = app.send_wait.as_ref().unwrap().key;
    app.complete_receipt(Receipt::Sent {
        id: "agent-b".into(),
        key,
        result: Ok(Disposition::Sent),
    });
    assert_eq!(app.editor.text(), "agent B draft");
    assert!(app.mutation_pending());
    app.complete_receipt(Receipt::Sent {
        id: "agent-a".into(),
        key: ReceiptId(0),
        result: Ok(Disposition::Sent),
    });
    assert!(app.mutation_pending(), "right target alone is not enough");
    release_send.send(()).unwrap();
    pump_until(&mut app, &worker, |app| !app.mutation_pending());
    app.selected = Some("agent-a".into());
    app.sync_editor_agent();
    assert!(app.editor.text().is_empty());
    assert_eq!(app.editor_revision, revision + 1);
}

#[test]
fn send_receipt_does_not_reclassify_a_slash_after_the_catalog_changes() {
    let id = AgentId::from("agent-a");
    let text = "/review  this plan\nwith context";
    for recognized_at_admission in [false, true] {
        let mut app = app();
        app.focus = Focus::Input;
        let known = commands(&[("review", "prompt")]);
        app.commands.insert(
            id.clone(),
            if recognized_at_admission {
                known.clone()
            } else {
                Vec::new()
            },
        );
        app.paste(text);
        app.key(code(CrosstermKeyCode::Enter));
        assert_eq!(app.editor.text(), text, "keep the draft until receipt");
        assert_eq!(app.history[&id], [text]);
        app.commands.insert(
            id.clone(),
            if recognized_at_admission {
                Vec::new()
            } else {
                known
            },
        );
        let (key, submission) = dispatch_queued_send(&mut app);
        assert_eq!(submission.text, text);
        assert_eq!(submission.catalogued_prompt, recognized_at_admission);
        if recognized_at_admission {
            app.editor.set_text("next draft");
            app.editor_revision += 1;
        }
        app.complete_receipt(Receipt::Sent {
            key,
            id: id.clone(),
            result: Ok(Disposition::Sent),
        });
        assert_eq!(
            app.editor.text(),
            if recognized_at_admission {
                "next draft"
            } else {
                ""
            }
        );
    }
}

#[test]
fn read_worker_panic_does_not_release_an_independent_send() {
    let (events, rx) = mpsc::channel();
    let (release_read, subscribe_gate) = mpsc::channel();
    let (release_send, send_gate) = mpsc::channel();
    let worker = Worker::start(FakeHost {
        events,
        subscribe_gate: Some(subscribe_gate),
        send_gate: FakeReceiptGate::new(std::sync::Mutex::new(Some(send_gate))),
        send_error: None,
    })
    .unwrap();
    let (mut app, feed) = connected_app();
    app.focus = Focus::Input;
    app.paste("agent A draft");
    app.key(code(CrosstermKeyCode::Enter));
    app.pump(&worker);
    assert_eq!(rx.recv_timeout(Duration::from_secs(1)).unwrap(), "send");
    drop(feed);
    app.drain_feed();
    app.link.state = Link::Down(Instant::now());
    app.pump(&worker);
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(1)).unwrap(),
        "subscribe"
    );
    drop(release_read);
    pump_until(&mut app, &worker, |app| {
        app.command_lane == sync::CommandLane::Closed
    });
    assert!(app.mutation_pending());
    assert_eq!(app.editor.text(), "agent A draft");
    assert!(app.issue_origins().next().is_none());
    release_send.send(()).unwrap();
    pump_until(&mut app, &worker, |app| !app.mutation_pending());
    assert!(app.editor.text().is_empty());
    assert!(rx.try_recv().is_err(), "neither a read nor a Send replayed");
}

#[test]
fn lost_catalog_does_not_keep_or_rearm_the_deferred_slash() {
    let (commands, rx) = mpsc::sync_channel(1);
    let (tx, replies) = mpsc::sync_channel(1);
    let worker = Worker::command_channels(commands, replies);
    let mut app = app();
    app.link.state = Link::Up;
    app.focus = Focus::Input;
    app.paste("/review");
    app.key(code(CrosstermKeyCode::Enter));
    assert!(app.popup.deferred_slash.is_some());
    app.pump(&worker);
    assert!(matches!(rx.try_recv(), Ok(Work::Commands(id)) if id == "agent-a".into()));
    app.paste("  keep precisely  ");
    let revision = app.editor_revision;
    drop(tx); // The Commands read ended without a completion.
    drop(rx);
    app.pump(&worker);
    assert_eq!(app.command_lane, sync::CommandLane::Closed);
    assert!(app.popup.deferred_slash.is_none());
    assert!(app.notice_text().contains("Slash submission not attempted"));
    assert!(app.history.is_empty());
    assert_eq!(app.editor.text(), "/review  keep precisely  ");
    assert_eq!(app.editor_revision, revision);
    assert!(app.pending.is_none());
    assert!(app.issue_origins().next().is_none());

    // Enter after closure fails synchronously; a second deferred wait must
    // not start, even though the exact edited draft is still in the composer.
    app.key(code(CrosstermKeyCode::Enter));
    assert!(app.popup.deferred_slash.is_none() && app.pending.is_none());
    assert_eq!(app.editor.text(), "/review  keep precisely  ");
    assert!(app.notice_text().contains("Slash submission not attempted"));

    app.editor.set_text("plain text is a separate receipt lane");
    app.key(code(CrosstermKeyCode::Enter));
    assert!(matches!(app.pending, Some(Work::Send(_))));
}

#[test]
fn unsent_custom_answer_retires_its_handoff_and_keeps_the_inbox_draft() {
    use demi_protocol::interaction::RequestBody;
    use demi_protocol::meta::DemiMeta;

    let (commands, rx) = mpsc::sync_channel(1);
    let (tx, replies) = mpsc::sync_channel(1);
    let worker = Worker::command_channels(commands, replies);
    let mut app = app();
    let mut input = text_request("input", "agent-a");
    let RequestBody::Elicitation(form) = &mut input.body else {
        unreachable!();
    };
    DemiMeta {
        continues_request: Some("choices".into()),
        ..DemiMeta::default()
    }
    .write(&mut form.meta);
    app.apply_snapshot(Ok(snapshot(vec![input])));
    app.open_inbox();
    app.key(code(CrosstermKeyCode::Enter));
    type_text(&mut app, " edited answer");
    let draft = app.inbox.editor.text();
    let revision = app.inbox.revision;
    app.pump(&worker);
    assert!(matches!(rx.try_recv(), Ok(Work::Subscribe(_))));
    // Cancel on the custom-input step requests its predecessor form again.
    app.answer_inbox(true);
    assert!(app.inbox.awaiting_custom_step.is_some());
    drop(tx);
    drop(rx);
    app.pump(&worker);
    assert!(app.inbox.awaiting_custom_step.is_none());
    assert!(!app.mutation_pending());
    assert!(app.inbox_editor_active());
    assert_eq!(app.inbox.editor.text(), draft);
    assert_eq!(app.inbox.revision, revision);
    let (request, issue) = app.inbox.request_issue.as_ref().unwrap();
    assert_eq!(request.0, "input");
    assert!(issue.contains("Answer not attempted"), "{issue}");
    assert!(app.issue_origins().next().is_none());
    type_text(&mut app, " still editing");
    assert_eq!(app.inbox.editor.text(), format!("{draft} still editing"));
}

#[test]
fn a_custom_choice_waits_only_if_the_mailbox_admits_its_answer() {
    use demi_protocol::interaction::RequestBody;
    use demi_protocol::meta::DemiMeta;

    let mut app = app();
    let mut choices = request(
        "choices",
        "agent-a",
        json!({"type":"string","enum":["Listed", "Custom"]}),
    );
    let RequestBody::Elicitation(form) = &mut choices.body else {
        unreachable!();
    };
    DemiMeta {
        custom_answer_option: Some("Custom".into()),
        ..DemiMeta::default()
    }
    .write(&mut form.meta);
    app.apply_snapshot(Ok(snapshot(vec![choices])));
    app.open_inbox();
    app.key(code(CrosstermKeyCode::Enter));
    app.key(key('j'));
    let enter = code(CrosstermKeyCode::Enter);
    app.key(enter);
    assert!(app.inbox.awaiting_custom_step.is_some());
    let (commands, rx) = mpsc::sync_channel(1);
    let (tx, replies) = mpsc::sync_channel(1);
    commands.try_send(Work::Snapshot).unwrap(); // Force a local mailbox refusal.
    let worker = Worker::command_channels(commands, replies);
    app.pump(&worker);
    assert!(app.inbox.awaiting_custom_step.is_none());
    assert!(
        app.inbox
            .request_issue
            .as_ref()
            .unwrap()
            .1
            .contains("mailbox full")
    );
    assert_eq!(app.inbox.choice_index, 1);
    assert!(matches!(rx.try_recv(), Ok(Work::Snapshot)));
    assert!(rx.try_recv().is_err()); // Demi didn't enqueue the answer on its own.

    app.key(enter); // The owner can choose again if the worker is still alive.
    app.pump(&worker);
    let Ok(Work::Respond {
        agent,
        id,
        revision,
        ..
    }) = rx.try_recv()
    else {
        panic!("expected owner retry");
    };
    tx.send(Completion::Responded {
        agent,
        id,
        revision,
        result: Ok(()),
    })
    .unwrap();
    app.pump(&worker);
    assert!(app.inbox.awaiting_custom_step.is_some());
    drop(tx);
    drop(rx);
    app.pump(&worker);
    assert!(
        app.inbox.awaiting_custom_step.is_some(),
        "a confirmed reply can still receive its successor from the feed"
    );
}

#[test]
fn a_lost_command_worker_retires_an_unsent_attach_without_waiting_for_send() {
    let (commands, rx) = mpsc::sync_channel(1);
    let (tx, replies) = mpsc::sync_channel(1);
    let worker = Worker::command_channels(commands, replies);
    let mut app = app();
    app.focus = Focus::Input;
    app.paste("send independently");
    app.key(code(CrosstermKeyCode::Enter));
    let (key, submission) = dispatch_queued_send(&mut app);
    app.pump(&worker);
    assert!(matches!(rx.try_recv(), Ok(Work::Subscribe(_))));
    let target = app.selected.clone().unwrap();
    app.start_action(HostAction::Attach(target.clone()));
    assert!(app.action.as_ref().unwrap().request.is_some());
    drop(tx);
    drop(rx);
    app.pump(&worker);
    assert!(app.action.is_none());
    assert!(
        app.notice_text()
            .contains("Attach to agent-a not attempted")
    );
    assert_eq!(
        app.issue_categories().next(),
        Some((&message::RecoveryOrigin::Attach(target), false))
    );
    assert!(app.mutation_pending());
    assert_eq!(app.editor.text(), "send independently");
    app.complete_receipt(Receipt::Sent {
        key,
        id: submission.id,
        result: Ok(Disposition::Sent),
    });
    assert!(!app.mutation_pending());
    assert!(app.editor.text().is_empty());
}

#[test]
fn lost_background_reply_does_not_leave_queued_work_permanently_fenced() {
    let (commands, rx) = mpsc::sync_channel(1);
    let (tx, replies) = mpsc::sync_channel(1);
    let worker = Worker::command_channels(commands, replies);
    let mut app = app();
    app.pump(&worker);
    assert!(matches!(rx.try_recv(), Ok(Work::Subscribe(_))));
    app.editor.set_text("keep this draft");
    assert!(app.queue(Work::Interrupt {
        id: "agent-a".into(),
        conversation_generation: 0
    }));
    drop(tx);
    drop(rx);
    app.pump(&worker);
    assert!(!app.mutation_pending());
    assert!(
        app.issue_origins().next().is_none(),
        "no handoff, no uncertainty"
    );
    assert_eq!(app.editor.text(), "keep this draft");
    assert!(app.notice_text().contains("not started"));
}

#[test]
fn failed_command_worker_releases_only_the_receipted_command() {
    let (events, event_rx) = mpsc::channel();
    drop(event_rx); // Resume panics in the host after admission.
    let worker = Worker::start(FakeHost {
        events,
        subscribe_gate: None,
        send_gate: Default::default(),
        send_error: None,
    })
    .unwrap();
    let mut app = app();
    app.editor.set_text("untouched");
    app.agents[0].lifecycle = Lifecycle::Interrupted { reason: None };
    type_text(&mut app, " ar");
    assert!(matches!(app.pending, Some(Work::Resume(_))));
    app.pump(&worker);
    let completion = worker.replies.recv_timeout(Duration::from_secs(1)).unwrap();
    assert!(matches!(
        &completion,
        Completion::Resumed(plan, Err(OperationError::Unconfirmed(_)))
            if plan.id().0 == "agent-a"
    ));
    assert!(matches!(
        worker.commands.try_send(Work::Snapshot),
        Err(mpsc::TrySendError::Disconnected(_))
    ));
    app.complete(completion);
    assert!(!app.mutation_pending());
    assert_eq!(app.editor.text(), "untouched");
    assert_eq!(
        app.issue_origins().collect::<Vec<_>>(),
        vec![&message::RecoveryOrigin::Mutation(
            "resume",
            "agent-a".into()
        )]
    );
}

#[test]
fn failed_one_shot_worker_keeps_the_originating_draft_and_names_the_check() {
    let (events, rx) = mpsc::channel();
    let (release_send, send_gate) = mpsc::channel();
    let worker = Worker::start(FakeHost {
        events,
        subscribe_gate: None,
        send_gate: FakeReceiptGate::new(std::sync::Mutex::new(Some(send_gate))),
        send_error: None,
    })
    .unwrap();
    let (mut app, _feed) = connected_app();
    app.focus = Focus::Input;
    app.paste("originating draft");
    app.key(code(CrosstermKeyCode::Enter));
    app.pump(&worker);
    assert_eq!(rx.recv_timeout(Duration::from_secs(1)).unwrap(), "send");
    drop(release_send); // Send panics in the receipt worker after admission.
    pump_until(&mut app, &worker, |a| !a.mutation_pending());
    assert_eq!(app.editor.text(), "originating draft");
    assert_eq!(
        app.issue_origins().next(),
        Some(&message::RecoveryOrigin::Send("agent-a".into()))
    );
    assert!(!rx.try_iter().any(|e| e == "send"), "did not replay");
}

#[test]
fn attach_setup_failure_is_an_issue_not_an_uncertain_handoff() {
    let mut app = app();
    let target = AgentId::from("agent-a");
    app.start_action(HostAction::Attach(target.clone()));
    app.complete(Completion::Action(Err(
        "could not open attach connection".into()
    )));
    assert!(app.action.is_none());
    assert_eq!(
        app.issue_categories().next(),
        Some((&message::RecoveryOrigin::Attach(target), false)),
    );
    app.open_issues();
    let shown = screen(&mut app, 90, 24);
    assert!(
        shown.contains("could not open attach connection"),
        "{shown}"
    );
    assert!(!shown.contains("handback not confirmed"), "{shown}");
}

#[test]
fn waiting_attach_and_inbox_reply_have_independent_progress_and_recovery() {
    let (event_tx, events) = mpsc::channel();
    let (release_attach, wait_for_turn) = mpsc::channel();
    let worker = Worker::start(FakeHost {
        events: event_tx,
        subscribe_gate: None,
        send_gate: FakeReceiptGate::new(std::sync::Mutex::new(Some(wait_for_turn))),
        send_error: None,
    })
    .unwrap();

    // Start from a loaded chat: the initial transcript read otherwise
    // races Attach preparation on an unrelated worker.
    let (mut app, _feed) = connected_app();
    app.start_action(HostAction::Attach("agent-a".into()));
    pump_until(&mut app, &worker, |a| {
        a.action.as_ref().unwrap().events.is_some()
    });
    assert_eq!(
        events.recv_timeout(Duration::from_secs(1)).unwrap(),
        "prepare"
    );

    app.inbox.requests = vec![text_request("req-b", "agent-b")];
    app.open_inbox();
    let revision = app.inbox.revision;
    app.answer_inbox(false);
    let progress = app.operation_progress();
    assert!(
        progress
            .iter()
            .any(|p| p.owner == sync::ProgressOwner::Answer("agent-b".into(), "req-b".into()))
    );
    assert!(
        progress
            .iter()
            .any(|p| p.text == "Attach to agent-a: waiting for turn")
    );

    let Some(Work::Respond {
        agent,
        id,
        revision: sent_revision,
        ..
    }) = app.pending.take()
    else {
        panic!("answer was queued");
    };
    assert_eq!(sent_revision, revision);
    app.inbox.requests.clear(); // a push arrived before the answer receipt
    app.complete(Completion::Responded {
        agent,
        id,
        revision,
        result: Err(OperationError::Unconfirmed("reply was lost".into())),
    });
    assert_eq!(app.operation_progress().len(), 1);
    assert_eq!(
        app.issue_origins().next(),
        Some(&message::RecoveryOrigin::Answer(
            "agent-b".into(),
            "req-b".into()
        ))
    );

    release_attach.send(()).unwrap();
    let end = Instant::now() + Duration::from_secs(3);
    let foreground = loop {
        if let Some(foreground) = app.pump(&worker) {
            break foreground;
        }
        assert!(Instant::now() < end, "attach did not reach the foreground");
        std::thread::sleep(Duration::from_millis(1));
    };
    assert_eq!(
        app.operation_progress()[0].text,
        "Checking attach to agent-a…"
    );
    foreground.done.send((foreground.action)()).unwrap();
    pump_until(&mut app, &worker, |a| a.action.is_none());
    assert!(app.operation_progress().is_empty());
    assert!(app.notice_text().contains("Pi still owns agent-a's writer"));
    app.lost("Disconnected".into());
    assert_eq!(
        app.issue_origins().cloned().collect::<Vec<_>>(),
        [message::RecoveryOrigin::Answer(
            "agent-b".into(),
            "req-b".into()
        )],
        "a confirmed Pi lease is not ambiguous; unrelated Check stays",
    );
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
        result: Err("Pi refused control".into()),
    });
    assert_eq!(app.editor.text(), "/session");
    assert!(app.notice_text().contains("Pi refused control"));
    assert!(app.issue_origins().next().is_none());
}

#[test]
fn successful_session_name_control_reports_agent_and_clears_its_draft() {
    let mut app = app();
    app.focus = Focus::Input;
    app.editor.set_text("/session");
    app.editor_revision = 3;
    assert!(app.queue(Work::Control {
        id: "agent-a".into(),
        action: AgentControl::SetSessionName {
            name: "daily".into()
        },
        revision: 3,
        conversation_generation: Some(0),
    }));
    assert!(app.editor.text().is_empty(), "consumed on admission");
    app.pending.take();
    app.complete(Completion::Controlled {
        id: "agent-a".into(),
        action: AgentControl::SetSessionName {
            name: "daily".into(),
        },
        result: Ok(AgentControlResult::SessionName {
            name: Some("daily".into()),
        }),
    });
    assert_eq!(app.editor.text(), "");
    assert_eq!(app.notice_text(), "Updated agent-a's session name to daily");
    assert!(!app.mutation_pending());
}

#[test]
fn old_inbox_completion_does_not_clear_another_request_or_new_draft() {
    let mut app = app();
    app.inbox.requests = vec![text_request("A", "agent-a"), text_request("B", "agent-b")];
    app.open_inbox();
    let revision = app.inbox.revision;
    app.key(code(CrosstermKeyCode::Enter));
    app.change_request(1);
    app.paste("B draft");
    let draft = app.inbox.editor.text();
    app.complete(Completion::Responded {
        agent: "agent-a".into(),
        id: "A".into(),
        revision,
        result: Ok(()),
    });
    assert_eq!(app.inbox.editor.text(), draft);
    let revision = app.inbox.revision;
    app.paste(" edited");
    app.complete(Completion::Responded {
        agent: "agent-b".into(),
        id: "B".into(),
        revision,
        result: Ok(()),
    });
    assert!(!app.inbox_editor_active());
    assert!(screen(&mut app, 54, 28).contains("B draft edited"));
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
fn texts(app: &App) -> Vec<String> {
    app.transcript
        .model
        .entries()
        .iter()
        .map(|e| serde_json::to_value(&e.update).unwrap()["content"]["text"].to_string())
        .collect()
}

#[test]
fn transcript_feed_projects_non_tail_updates_and_appends_in_one_batch() {
    let mut app = app();
    app.transcript.agent = Some("agent-a".into());
    app.hydrated(
        None,
        page(
            vec![
                say("agent-a", 1, "m1", "First"),
                say("agent-a", 2, "m2", "Second"),
            ],
            Some(cursor(2)),
            None,
        ),
    );
    assert!(screen(&mut app, 80, 16).contains("First"));
    app.event(say("agent-a", 3, "m3", "Third"));
    app.event(say("agent-a", 4, "m1", " changed"));
    app.event(say("agent-a", 5, "m1", " twice"));
    app.event(say("agent-a", 6, "m3", " streamed"));
    app.transcript.sync_entries();
    app.rebuild_chat_keys();
    let drawn = screen(&mut app, 80, 16);
    for text in ["First changed twice", "Second", "Third streamed"] {
        assert!(drawn.contains(text), "{text} missing from {drawn}");
    }
    assert!(app.transcript.changed_entries.is_empty());
}

#[test]
fn transcript_scroll_and_expansion_restore_when_returning_to_a_peer_agent() {
    let mut app = app();
    app.focus = Focus::Transcript;
    let entries: Vec<_> = (1..=60)
        .map(|seq| {
            say(
                "agent-a",
                seq,
                &format!("message-{seq}"),
                &format!("entry-{seq}"),
            )
        })
        .collect();
    let initial = page(entries.clone(), Some(cursor(12)), None);
    app.transcript.agent = Some("agent-a".into());
    app.transcript.hydration = Hydration::Ready(initial.transcript.cursor);
    app.transcript.model = Transcript::from_entries(initial.transcript.entries);
    app.transcript.reset_entries();
    app.rebuild_chat_keys();
    // Focus is an exact normalized block; the stable ID survives prepending.
    app.transcript.view.focused = Some(0);
    let _ = screen(&mut app, 80, 12);
    assert!(app.transcript.previous_max > 1);
    app.transcript.view.scroll = app.transcript.previous_max / 2;
    let _ = screen(&mut app, 80, 12);
    let rail = |view: &mut TranscriptView, id| {
        let start = view.item_start(id).unwrap();
        view.snapshot_lines(view.layout_width().unwrap())[start].spans[0]
            .style
            .fg
            .unwrap()
    };
    let agent_color = rail(&mut app.transcript.view, 0);
    let saved_scroll = app.transcript.view.scroll;
    let (saved_item, saved_offset) = app.transcript.view.scroll_anchor().unwrap().parts();
    assert!(saved_scroll < app.transcript.previous_max);
    app.link.state = Link::Subscribing;

    let (events, _received) = mpsc::channel();
    let worker = Worker::start(FakeHost {
        events,
        subscribe_gate: None,
        send_gate: Default::default(),
        send_error: None,
    })
    .unwrap();
    app.selected = Some("agent-b".into());
    app.pump(&worker);
    assert!(
        app.transcript_context
            .contains_key(&(AgentId::from("agent-a"), false))
    );

    app.selected = Some("agent-a".into());
    app.pump(&worker);
    assert_eq!(
        app.transcript_context
            .get(&(AgentId::from("agent-a"), false))
            .map(|context| context.scroll),
        Some(saved_scroll),
        "an empty, still-hydrating thread must not replace its saved context"
    );
    // The new page starts with another sender. That must not reassign the
    // returning agent's color, even though the renderer was replaced.
    let older =
        demi_protocol::envelope::format_agent_message("Scout", &"scout".into(), "older-entry");
    let mut shifted = vec![
        serde_json::from_value(json!({
            "agentId":"agent-a", "cursor":cursor(0), "at":0,
            "event":{"type":"update", "data":{"sessionUpdate":"user_message_chunk",
                "messageId":"older-message", "content":{"type":"text", "text":older},
                "_meta":{"demi":{"origin":"agent"}}}}
        }))
        .unwrap(),
    ];
    shifted.extend(entries);
    let refreshed = page(shifted, Some(cursor(60)), None);
    app.hydrated(None, refreshed.clone());

    assert_eq!(app.transcript.view.focused, Some(1));
    assert_eq!(app.transcript.view.scroll, saved_scroll);
    let _ = screen(&mut app, 80, 12);
    assert_eq!(rail(&mut app.transcript.view, 1), agent_color);
    assert_ne!(rail(&mut app.transcript.view, 0), agent_color);
    assert_eq!(
        app.transcript.view.scroll_anchor().unwrap().parts(),
        (saved_item + 1, saved_offset),
        "prepending must preserve the item and offset, not the numeric scroll row"
    );

    // A second refresh before the next paint skips saving the pending viewport.
    for _ in 0..2 {
        app.rehydrate();
        app.transcript.hydrate_due = false;
        app.hydrated(None, refreshed.clone());
    }
    let _ = screen(&mut app, 80, 12);
    assert_eq!(rail(&mut app.transcript.view, 1), agent_color);
}

#[test]
fn newest_page_replacement_resets_renderer_state_and_returns_to_the_tail() {
    let mut app = app();
    app.transcript.agent = Some("agent-a".into());
    app.chat.all_activity = true;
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
    app.transcript.view.expanded.insert(0);
    app.transcript.view.focused = Some(0);
    let _ = screen(&mut app, 100, 25);
    assert!(app.transcript.view.scroll > 0);
    app.transcript.view.scroll = 0;
    assert!(screen(&mut app, 100, 25).contains("OLD_FIRST"));
    app.transcript.view.scroll = 5;

    app.rehydrate();
    app.transcript.hydrate_due = false;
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
    assert!(app.transcript.view.expanded.is_empty());
    assert_eq!(app.transcript.view.focused, None);
    let _ = screen(&mut app, 100, 25);
    assert_eq!(
        app.transcript.view.scroll,
        app.transcript
            .view
            .max_scroll(app.hit_rects.transcript_inner.height as usize),
        "newest-page hydration follows the tail after reconnect"
    );
    app.transcript.view.scroll = 0;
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
        send_gate: Default::default(),
        send_error: None,
    })
    .unwrap();
    let mut app = app();
    app.link.state = Link::Up;
    app.transcript.previous_max = 900;
    app.transcript.view.scroll = 50;
    app.transcript.agent = Some("agent-a".into());
    app.transcript.hydration = Hydration::Ready(Some(cursor(3)));
    app.selected = Some("agent-b".into());
    app.pump(&worker);
    assert_eq!(app.transcript.previous_max, 0);
    assert_eq!(app.transcript.view.scroll, 0);
    assert_eq!(app.transcript.hydration, Hydration::Loading(vec![]));
    pump_until(&mut app, &worker, |a| {
        a.transcript.hydration == Hydration::Ready(None)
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
    app.transcript.agent = Some("agent-a".into());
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
    assert!(app.transcript.model_changed);
    // A snapshot changed the transcript out of band: fetch it again.
    let mut marker = say("agent-a", 6, "m2", "");
    marker.event = AgentEvent::Hydrated;
    app.event(marker);
    assert!(
        app.transcript.hydrate_due && matches!(app.transcript.hydration, Hydration::Loading(_))
    );
    assert!(app.since().is_empty(), "nothing to resume until it is back");
    // The worker starts the queued fetch; any earlier response is stale.
    app.hydrated(None, page(vec![], Some(cursor(5)), None));
    assert!(app.transcript.hydrate_due);
    app.transcript.hydrate_due = false;
    app.hydrated(
        None,
        page(vec![say("agent-a", 6, "x", "fresh")], Some(cursor(6)), None),
    );
    assert_eq!(texts(&app), ["\"fresh\""]);
    app.notify(Notification::Resync(demi_protocol::daemon::IdParams {
        id: "agent-a".into(),
    }));
    assert!(matches!(app.transcript.hydration, Hydration::Loading(_)));
}

#[test]
fn scrolling_above_the_page_prepends_older_history_in_place() {
    let mut app = app();
    app.transcript.agent = Some("agent-a".into());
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
    app.transcript.view.expanded.insert(0);
    app.focus = Focus::Transcript;
    screen(&mut app, 100, 30);
    app.transcript.view.scroll = 0;
    app.key(key('k'));
    assert!(app.older_history_pending());
    app.hydrated(
        Some(older),
        page(vec![say("agent-a", 1, "m1", "old")], None, None),
    );
    assert_eq!(texts(&app), ["\"old\"", "\"new\""]);
    assert_eq!(app.transcript.older, None);
    assert!(
        app.transcript.view.expanded.contains(&1),
        "expansion follows its entry"
    );
    assert_eq!(app.notice_text(), "Start of history");
    // A stale older page (another position) is ignored.
    app.hydrated(
        Some(older),
        page(vec![say("agent-a", 0, "m0", "x")], None, None),
    );
    assert_eq!(texts(&app).len(), 2);
}

fn comma_position(index: usize) -> TranscriptPosition {
    TranscriptPosition { launch: 1, index }
}

fn comma_pager() -> (
    App,
    Worker,
    mpsc::Receiver<Work>,
    mpsc::SyncSender<Completion>,
) {
    let mut app = app();
    app.link.state = Link::Up;
    app.transcript.agent = app.selected.clone();
    app.focus = Focus::Transcript;
    app.hydrated(
        None,
        page(
            vec![say("agent-a", 1000, "new", "Newest response")],
            Some(cursor(1000)),
            Some(comma_position(900)),
        ),
    );
    // The live loop acknowledges this after syncing the view, before draw.
    app.transcript.model_changed = false;
    let (commands, rx) = mpsc::sync_channel(1);
    let (tx, replies) = mpsc::sync_channel(1);
    screen(&mut app, 36, 10);
    app.key(key(','));
    assert_eq!(app.transcript.view.focused, Some(0));
    assert!(
        !app.older_history_pending(),
        "first comma selects the loaded reply"
    );
    (app, Worker::command_channels(commands, replies), rx, tx)
}

fn expect_comma_page(rx: &mpsc::Receiver<Work>, visit: u64, index: usize) {
    assert!(
        matches!(rx.try_recv(), Ok(Work::Hydrate { id, visit: v, before: Some(before) })
        if id == "agent-a".into() && v == visit && before == comma_position(index))
    );
}

#[test]
fn comma_pages_past_quiet_only_rows_and_stops_at_the_nearest_new_heading() {
    let (mut app, worker, rx, tx) = comma_pager();
    let visit = app.chat.visit;
    app.key(key('.'));
    assert!(!app.older_history_pending());
    app.key(key(','));
    app.pump(&worker);
    expect_comma_page(&rx, visit, 900);
    for (current, next) in [(900, 700), (700, 500)] {
        let report = screen(&mut app, 36, 10);
        assert!(report.contains("Loading older history"), "{report}");
        let focused = app.transcript.view.focused.unwrap();
        app.key(key(',')); // no additional work, even on another press while waiting
        app.pump(&worker);
        assert!(rx.try_recv().is_err());
        tx.send(Completion::Hydrated {
            id: "agent-a".into(),
            visit,
            before: Some(comma_position(current)),
            result: Ok(page(
                vec![tool_call(
                    "agent-a",
                    current as u64,
                    &format!("hidden-{current}"),
                    "quiet",
                )],
                None,
                Some(comma_position(next)),
            )),
        })
        .unwrap();
        app.pump(&worker);
        expect_comma_page(&rx, visit, next);
        assert_eq!(app.transcript.view.focused, Some(focused + 1));
    }
    tx.send(Completion::Hydrated {
        id: "agent-a".into(),
        visit,
        before: Some(comma_position(500)),
        result: Ok(page(
            vec![
                say("agent-a", 399, "older", "Another prior response"),
                say("agent-a", 400, "nearest", "Nearest prior response"),
                tool_call("agent-a", 401, "hidden", "quiet"),
            ],
            None,
            Some(comma_position(300)),
        )),
    })
    .unwrap();
    app.pump(&worker);
    assert_eq!(app.transcript.view.focused, Some(1));
    let image = screen(&mut app, 36, 10);
    assert!(image.contains("Nearest prior response"), "{image}");
    assert!(!app.older_history_pending());
    assert!(!matches!(
        rx.try_recv(),
        Ok(Work::Hydrate { .. } | Work::SetChatBlockSeen(_))
    ));
}

#[test]
fn comma_stops_on_exhaustion_gap_and_nonadvancing_cursor() {
    let gap = Some(comma_position(700));
    for (before, unavailable, notice, len) in [
        (None, vec![], "Start of history", 2),
        (gap, vec![1], "History incomplete", 2),
        (
            Some(comma_position(900)),
            vec![],
            "Older history did not advance",
            1,
        ),
        (
            Some(comma_position(901)),
            vec![],
            "Older history did not advance",
            1,
        ),
    ] {
        let (mut app, worker, rx, tx) = comma_pager();
        let visit = app.chat.visit;
        app.key(key(','));
        app.pump(&worker);
        expect_comma_page(&rx, visit, 900);
        let entry = if unavailable.is_empty() {
            tool_call("agent-a", 800, "hidden", "quiet")
        } else {
            // Rows beyond a gap are still browsable, but not proven nearest.
            say("agent-a", 800, "beyond", "Visible beyond gap")
        };
        let mut older = page(vec![entry], None, before);
        older.unavailable_launches = unavailable;
        tx.send(Completion::Hydrated {
            id: "agent-a".into(),
            visit,
            before: Some(comma_position(900)),
            result: Ok(older),
        })
        .unwrap();
        app.pump(&worker);
        assert!(!app.older_history_pending());
        assert!(app.notice_text().contains(notice));
        assert_eq!(app.transcript.model.entries().len(), len);
        assert_eq!(app.transcript.view.focused, Some(len as u64 - 1));
        assert!(!matches!(
            rx.try_recv(),
            Ok(Work::Hydrate { .. } | Work::SetChatBlockSeen(_))
        ));
    }
}

#[test]
fn stale_comma_completion_never_moves_the_current_selection() {
    for cancel in [
        "focus",
        "resize",
        "viewport",
        "dot",
        "composer",
        "visit",
        "failure",
        "presentation",
    ] {
        let (mut app, worker, rx, tx) = comma_pager();
        let visit = app.chat.visit;
        app.key(key(','));
        app.pump(&worker);
        expect_comma_page(&rx, visit, 900);
        match cancel {
            "focus" => {
                app.project_terminal_focus(false);
                app.project_terminal_focus(true);
            }
            "resize" => app.terminal_resized(),
            "viewport" => {
                screen(&mut app, 45, 11);
            }
            "dot" => {
                app.key(key('.'));
            }
            "composer" => {
                app.key(key('i'));
            }
            "visit" => {
                app.selected = Some("agent-b".into());
                app.pump(&worker);
                app.selected = Some("agent-a".into());
                app.pump(&worker);
                app.transcript.hydrate_due = false;
                app.hydrated(
                    None,
                    page(
                        vec![say("agent-a", 1000, "returned", "New visit")],
                        Some(cursor(1000)),
                        Some(comma_position(900)),
                    ),
                );
                app.transcript.model_changed = false;
                screen(&mut app, 36, 10);
                app.focus = Focus::Transcript;
                app.key(key(','));
                assert_ne!(app.chat.visit, visit);
            }
            "presentation" => app.chat_presentation_done(
                demi_protocol::chat::SetChatPresentationParams {
                    id: "agent-a".into(),
                    all_activity: true,
                },
                Ok(()),
            ),
            "failure" => {}
            _ => unreachable!(),
        }
        tx.send(Completion::Hydrated {
            id: "agent-a".into(),
            visit,
            before: Some(comma_position(900)),
            result: if cancel == "failure" {
                Err("RPC ended".into())
            } else {
                Ok(page(
                    vec![say("agent-a", 800, "late", "Late reply")],
                    None,
                    Some(comma_position(700)),
                ))
            },
        })
        .unwrap();
        app.pump(&worker);
        let len = if matches!(cancel, "visit" | "failure") {
            1
        } else {
            2
        };
        assert_eq!(app.transcript.model.entries().len(), len, "{cancel}");
        let expected_selection = (cancel != "presentation").then_some(len as u64 - 1);
        assert_eq!(app.transcript.view.focused, expected_selection, "{cancel}");
        assert!(!app.older_history_pending(), "{cancel}");
        assert!(!matches!(
            rx.try_recv(),
            Ok(Work::Hydrate { .. } | Work::SetChatBlockSeen(_))
        ));
        if cancel == "failure" {
            assert!(matches!(app.link.state, Link::Down(_)));
        }
    }
}

#[test]
fn rehydrate_fences_a_delayed_older_page_error_without_losing_the_link() {
    let (mut app, worker, rx, tx) = comma_pager();
    let visit = app.chat.visit;
    app.key(key(','));
    app.pump(&worker);
    expect_comma_page(&rx, visit, 900);
    app.rehydrate();
    assert!(!app.older_history_pending());
    tx.send(Completion::Hydrated {
        id: "agent-a".into(),
        visit,
        before: Some(comma_position(900)),
        result: Err("superseded older request failed".into()),
    })
    .unwrap();
    app.pump(&worker);
    assert_eq!(app.link.state, Link::Up);
    assert!(
        matches!(rx.try_recv(), Ok(Work::Hydrate { id, visit: v, before: None })
        if id == "agent-a".into() && v == visit)
    );
    assert!(matches!(app.transcript.hydration, Hydration::Loading(_)));
}

#[test]
fn comma_still_steps_through_loaded_history_when_offline() {
    let (mut app, _, _, _) = comma_pager();
    app.transcript.view.focused = None;
    app.lost("offline".into());
    screen(&mut app, 36, 10);
    app.key(key(','));
    assert_eq!(app.transcript.view.focused, Some(0));
    app.key(key(','));
    assert!(!app.older_history_pending());
}

#[test]
fn comma_ignores_reported_gaps_outside_the_returned_launch_interval() {
    let (mut app, worker, rx, tx) = comma_pager();
    let visit = app.chat.visit;
    let start = TranscriptPosition {
        launch: 4,
        index: 100,
    };
    let middle = TranscriptPosition {
        launch: 3,
        index: 50,
    };
    let end = TranscriptPosition {
        launch: 2,
        index: 50,
    };
    app.transcript.older = Some(start);
    app.key(key(','));
    app.pump(&worker);
    for (requested, next, entries, gap) in [
        (start, middle, vec![], 5), // A newer missing launch was already passed.
        (
            middle,
            end,
            vec![say("agent-a", 55, "found", "Nearest available reply")],
            1,
        ),
    ] {
        assert!(
            matches!(rx.try_recv(), Ok(Work::Hydrate { before: Some(before), .. }) if before == requested)
        );
        let mut older = page(entries, None, Some(next));
        older.unavailable_launches = vec![gap];
        tx.send(Completion::Hydrated {
            id: "agent-a".into(),
            visit,
            before: Some(requested),
            result: Ok(older),
        })
        .unwrap();
        app.pump(&worker);
        screen(&mut app, 36, 10);
        assert!(app.transcript.history_gap, "the wider gap is still visible");
    }
    assert_eq!(app.transcript.view.focused, Some(0));
    assert!(!app.older_history_pending());
    assert!(screen(&mut app, 36, 10).contains("History gap"));
}

/// The TUI shows a page as served, even one repeating message keys; a live
/// chunk merges into the last copy only.
#[test]
fn a_page_repeating_message_keys_is_shown_as_served() {
    let mut app = app();
    app.transcript.agent = Some("agent-a".into());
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
    app.transcript.agent = Some("agent-a".into());
    let mut missing = page(vec![], None, None);
    missing.unavailable_launches = vec![1, 2];
    app.hydrated(None, missing);
    assert!(app.transcript.history_gap);
    assert!(
        app.notice_text().contains("History incomplete") && app.notice_text().contains("[1, 2]")
    );
    app.rehydrate();
    app.transcript.hydrate_due = false; // the newest-page request is in flight
    app.complete(Completion::Hydrated {
        id: "agent-a".into(),
        visit: app.chat.visit,
        before: None,
        result: Err("connection closed".into()),
    });
    assert!(matches!(app.link.state, Link::Down(_)));
    assert!(!app.link.connected);
    assert!(app.transcript.history_gap);
    assert!(app.notice_text().contains("History incomplete"));
}

#[test]
fn rows_and_removals_are_pushed_and_a_lost_stream_resubscribes_from_the_cursor() {
    let mut app = app();
    let (tx, feed) = mpsc::sync_channel(16);
    app.link.feed = Some(feed);
    app.link.state = Link::Up;
    app.transcript.agent = Some("agent-a".into());
    app.transcript.hydration = Hydration::Ready(Some(cursor(7)));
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
    assert!(!app.link.connected && app.link.feed.is_none());
    assert!(matches!(app.link.state, Link::Down(_)));
    assert_eq!(app.since(), BTreeMap::from([("agent-a".into(), cursor(7))]));
    // Lagged resubscribes at once, still from the cursor.
    let (tx, feed) = mpsc::sync_channel(16);
    app.link.feed = Some(feed);
    app.link.state = Link::Up;
    tx.send(Feed::Note(Notification::Lagged)).unwrap();
    app.drain_feed();
    assert!(matches!(app.link.state, Link::Down(at) if at <= Instant::now()));
}

fn agent(id: &str, lifecycle: Value, status: &str, extra: Value) -> AgentRow {
    let mut v = json!({"id":id,"name":id,"role":"worker","depth":0,"harness":"pi","cwd":"/tmp",
        "lifecycle":lifecycle,"status":status,"openRequests":0});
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
fn help_overlay_blocks_mouse_selection_and_transcript_scrolling() {
    let mut app = app();
    app.agents = vec![row("w1"), row("w2"), row("w3")];
    app.selected = Some("w2".into());
    screen(&mut app, 100, 28);
    app.help = true;
    let transcript = app.hit_rects.transcript_inner;
    app.transcript.view.scroll = 4;

    app.mouse(
        MouseEventKind::ScrollDown,
        transcript.x + 1,
        transcript.y + 1,
    );

    assert_eq!(app.selected, Some("w2".into()));
    assert_eq!(app.focus, Focus::Transcript);
    assert_eq!(app.transcript.view.scroll, 4);

    app.inbox.requests = vec![text_request("A", "agent-a")];
    app.open_inbox();
    app.inbox.detail_open = true;
    let draft = app.inbox.editor.text();
    app.paste("hidden paste");
    assert_eq!(app.inbox.editor.text(), draft);
}

#[test]
fn full_message_wheel_owns_its_area_and_click_does_not_open_the_header() {
    let mut app = nested_app();
    app.notice(
        message::Severity::Info,
        (0..24)
            .map(|i| format!("message line {i:02}\n"))
            .collect::<String>(),
    );
    type_text(&mut app, " cn");
    let initial = screen(&mut app, 36, 15);
    assert!(initial.contains("message line 00"));
    app.mouse(MouseEventKind::ScrollDown, 2, 14); // Footer is outside the modal.
    assert!(screen(&mut app, 36, 15).contains("message line 00"));
    app.mouse(MouseEventKind::ScrollDown, 2, 4);
    let scrolled = screen(&mut app, 36, 15);
    assert!(scrolled.contains("message line 03") && !scrolled.contains("message line 00"));
    app.mouse(
        MouseEventKind::Down(crossterm::event::MouseButton::Left),
        1,
        0,
    );
    assert!(app.message.is_open() && !app.desk_is_open() && app.chat_header.detail.is_none());
    app.key(code(CrosstermKeyCode::Up));
    assert!(screen(&mut app, 36, 15).contains("message line 02"));
    app.key(code(CrosstermKeyCode::Esc));
    assert!(!app.message.is_open());
    assert_eq!(app.selected, Some("director".into()));
}

#[test]
fn selected_picker_marker_keeps_its_exact_glyph_and_space() {
    let mut app = App {
        popup: PopupState {
            picker: Some(Picker::new(
                "agent-a".into(),
                PickerKind::Thinking,
                ModelsResult {
                    thinking: Some("high".into()),
                    ..thinking_levels()
                },
                String::new(),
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
    let selected = buffer_rows(terminal.backend().buffer())
        .into_iter()
        .find_map(|line| {
            let start = line.find("›")?;
            let end = start + "› high  ".len();
            Some(line[start..end].to_owned())
        })
        .unwrap();
    assert_eq!(selected, "› high  ");
}

#[test]
fn compact_picker_wheel_only_moves_the_highlight_inside_the_modal() {
    let mut app = nested_app();
    app.focus = Focus::Input;
    app.editor.set_text("/model filter");
    let options: Vec<_> = (0..24)
        .map(|i| PickerOption {
            value: format!("provider/model-{i:02}"),
            detail: None,
            name: format!("model-{i:02}"),
        })
        .collect();
    let mut picker = Picker::new(
        "director".into(),
        PickerKind::Model,
        ModelsResult::default(),
        String::new(),
        app.editor_revision,
    );
    picker.options = options;
    app.popup.picker = Some(picker);
    screen(&mut app, 36, 2);
    assert!(
        app.hit_rects.picker.is_empty(),
        "no visible choice, no wheel hit"
    );
    screen(&mut app, 36, 15);
    let area = app.hit_rects.picker;
    app.mouse(MouseEventKind::ScrollDown, area.x, area.y - 1);
    assert_eq!(app.popup.picker.as_ref().unwrap().index, 0);
    app.mouse(MouseEventKind::ScrollDown, area.x, area.y + 1);
    assert!(screen(&mut app, 36, 15).contains("› provider/model-01"));
    app.key(code(CrosstermKeyCode::Down));
    assert!(screen(&mut app, 36, 15).contains("› provider/model-02"));
    app.mouse(
        MouseEventKind::Down(crossterm::event::MouseButton::Left),
        1,
        0,
    );
    assert!(!app.desk_is_open() && app.chat_header.detail.is_none());
    assert!(app.popup.picker.is_some() && app.pending.is_none());
    app.key(code(CrosstermKeyCode::Esc));
    assert_eq!(app.editor.text(), "/model filter");
    assert!(app.popup.picker.is_none());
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

fn opened(r: InteractionRequest, seq: u64) -> Notification {
    Notification::Event(EventEnvelope {
        agent_id: r.agent_id.clone(),
        cursor: cursor(seq),
        at: demi_protocol::ids::Timestamp(seq),
        event: AgentEvent::InteractionOpen(r),
    })
}
fn closed(id: &str, agent: &str, seq: u64) -> Notification {
    serde_json::from_value(json!({"method":"event","params":{"agentId":agent,
        "cursor":cursor(seq),"at":seq,"event":{"type":"interaction_close",
        "data":{"request_id":id,"outcome":"answered"}}}}))
    .unwrap()
}

#[test]
fn a_new_open_question_rings_once() {
    let mut app = app();
    let (tx, feed) = mpsc::sync_channel(16);
    app.link.feed = Some(feed);
    // Pushes before the first list don't ring, nor do questions already
    // open when the TUI starts.
    tx.send(Feed::Note(opened(text_request("A", "agent-a"), 1)))
        .unwrap();
    app.drain_feed();
    app.apply_snapshot(Ok(snapshot(vec![text_request("A", "agent-a")])));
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
    tx.send(Feed::Note(closed("B", "agent-b", 4))).unwrap();
    app.drain_feed();
    assert_eq!(app.inbox.requests.len(), 1);
    // Opened and closed within one batch (a replay): no ring.
    tx.send(Feed::Note(opened(text_request("C", "agent-b"), 5)))
        .unwrap();
    tx.send(Feed::Note(closed("C", "agent-b", 6))).unwrap();
    app.drain_feed();
    assert!(!std::mem::take(&mut app.inbox.bell));
    assert_eq!(app.inbox.requests.len(), 1);
}

#[test]
fn footer_omits_the_active_pane_name() {
    let mut app = app();
    for focus in [
        Focus::Directors,
        Focus::Projects,
        Focus::Transcript,
        Focus::Input,
        Focus::Inbox,
    ] {
        app.focus = focus;
        let text = screen(&mut app, 100, 30);
        let footer = text.lines().last().expect("footer");
        for pane in ["DIRECTORS", "PROJECTS", "TRANSCRIPT", "INPUT", "INBOX"] {
            assert!(
                !footer.contains(pane),
                "{focus:?} footer contains {pane}: {footer}"
            );
        }
    }
}

#[test]
fn leader_chat_shortcuts_open_directors_or_desk_without_editing_or_sending() {
    let mut app = nested_app();
    app.focus = Focus::Input;
    app.key(code(CrosstermKeyCode::Esc));
    app.editor.set_text("keep me");
    for focus in [
        Focus::Transcript,
        Focus::Input,
        Focus::Directors,
        Focus::Projects,
        Focus::Inbox,
    ] {
        app.focus = focus;
        for (shortcut, title) in [('g', "Directors ▾"), ('w', "Project desk")] {
            app.key(key(' '));
            app.key(repeat(CrosstermKeyCode::Char(shortcut)));
            assert!(
                app.chat_header.detail.is_none() && !app.desk_is_open(),
                "repeat must not open {title}"
            );
            assert_eq!(leader_menu(&app), Some(LeaderMenu::Root));
            app.key(code(CrosstermKeyCode::Esc));
            assert!(app.leader.is_none());
            app.key(key(' '));
            app.key(key(shortcut));
            assert!(app.desk_is_open(), "{focus:?}");
            assert_eq!(app.directors_open(), shortcut == 'g', "{focus:?}");
            let text = screen(&mut app, 80, 24);
            assert!(text.contains(title), "{text}");
            app.key(key('q'));
            assert!(app.quit_confirmation.is_none() && app.leader.is_none());
            app.key(code(CrosstermKeyCode::Esc));
            assert_eq!(app.focus, focus);
            assert_eq!(app.editor.text(), "keep me");
            assert_eq!(app.selected, Some("director".into()));
            assert!(app.pending.is_none());
        }
    }
}

#[test]
fn normal_d_and_p_do_not_open_choosers_and_space_respects_editor_modes() {
    let mut app = nested_app();
    app.focus = Focus::Input;
    app.key(code(CrosstermKeyCode::Esc));
    app.editor.set_text("keep until deleted");
    app.key(key('p'));
    assert!(!app.desk_is_open() && app.chat_header.detail.is_none());
    assert_eq!(app.editor.text(), "keep until deleted");
    app.key(key('%'));
    app.key(key('d'));
    assert!(!app.desk_is_open() && app.chat_header.detail.is_none());
    assert_eq!(app.editor.text(), "");

    app.key(key('v'));
    app.key(key(' '));
    assert!(
        app.leader.is_none(),
        "ignored Select-mode Space cannot open the leader"
    );
    for sequence in [" g", " w"] {
        type_text(&mut app, sequence);
        assert!(
            !app.desk_is_open() && app.chat_header.detail.is_none(),
            "Select mode guards {sequence}"
        );
        assert_eq!(app.editor.mode(), Mode::Select);
    }
    app.key(code(CrosstermKeyCode::Esc));
    app.editor.set_text("");
    for ch in ['i', 'd', 'p', 'q'] {
        app.key(key(ch));
    }
    assert_eq!(app.editor.text(), "dpq");
    app.key(code(CrosstermKeyCode::Esc));
    app.key(key('r'));
    app.key(key('d'));
    assert!(
        !app.desk_is_open() && app.chat_header.detail.is_none(),
        "replace takes its character"
    );
    assert_eq!(app.editor.text(), "dpqd");
    app.key(key('r'));
    app.key(key(' '));
    assert_eq!(app.editor.text(), "dpqd ");
    assert!(app.leader.is_none(), "replace also takes Space");
    app.key(key('p'));
    assert!(app.pending.is_none(), "the replace command consumed Space");
    app.key(key('m'));
    app.key(key(' '));
    assert!(app.leader.is_none(), "pending operator takes Space");
}

#[test]
fn a_stray_printable_burst_cannot_accept_quit_even_after_repaint() {
    let mut app = nested_app();
    app.editor.set_text("The director draft");
    type_text(&mut app, "Peer req");
    assert!(screen(&mut app, 40, 22).contains("q quit TUI"));
    type_text(&mut app, "uest");
    let view = screen(&mut app, 40, 22);
    assert!(
        view.contains("Quit disarmed") && !view.contains("q quit TUI"),
        "{view}"
    );
    app.key(key('q'));
    app.key(code(CrosstermKeyCode::Enter));
    assert!(!app.quit && app.pending.is_none() && app.quit_confirmation.is_some());
    app.key(code(CrosstermKeyCode::Esc));
    assert!(app.quit_confirmation.is_none());
    assert_eq!(app.editor.text(), "The director draft");

    type_text(&mut app, " q");
    screen(&mut app, 40, 22);
    app.key(key('q'));
    assert!(app.quit, "a fresh deliberate quit still works");
}

#[test]
fn clean_quit_does_not_require_a_review_for_running_or_attached_agents() {
    let mut app = app();
    app.agents[0].status = RunStatus::Thinking;
    app.agents[1].lifecycle = Lifecycle::Attached;
    type_text(&mut app, " q");
    assert!(app.quit && app.quit_confirmation.is_none());
}

#[test]
fn quit_counts_changed_answers_and_exact_unconfirmed_checks_not_defaults() {
    for local in ["default", "edited", "unconfirmed", "retired"] {
        let mut app = app();
        let who = AgentId::from("agent-a");
        app.inbox.requests = vec![text_request("exact", "agent-a")];
        app.clamp_inbox();
        assert_eq!(app.inbox.editor.text(), "default-exact");
        match local {
            "edited" => app.inbox.editor.set_text("my local answer"),
            "unconfirmed" | "retired" => {
                app.answer_failed(
                    who.clone(),
                    "exact".into(),
                    OperationError::Unconfirmed("lost receipt".into()),
                );
                if local == "retired" {
                    app.close_inbox_request(
                        &who,
                        &"exact".into(),
                        demi_protocol::interaction::CloseOutcome::Answered,
                    );
                }
            }
            _ => {}
        }
        type_text(&mut app, " q");
        match local {
            "edited" => assert!(screen(&mut app, 40, 22).contains("agent-a · answer")),
            "unconfirmed" => {
                assert!(screen(&mut app, 40, 22).contains("Local answer checks lost (1)."))
            }
            _ => assert!(app.quit && app.quit_confirmation.is_none(), "{local}"),
        }
    }
}

#[test]
fn quit_confirmation_requires_a_visible_deliberate_q() {
    let mut app = nested_app();
    app.focus = Focus::Input;
    app.key(code(CrosstermKeyCode::Esc));
    app.editor.set_text("draft");
    type_text(&mut app, " q");
    assert!(!app.quit);
    app.key(key('q'));
    assert!(!app.quit, "must paint before accepting");
    let text = screen(&mut app, 40, 22);
    assert!(
        text.contains("Quit Demi?")
            && text.contains("q quit TUI")
            && text.contains("Unsaved")
            && text.contains("Esc Cancel"),
        "{text}"
    );
    app.key(code(CrosstermKeyCode::Enter));
    app.key(repeat(CrosstermKeyCode::Char('q')));
    app.key(ctrl('q'));
    app.paste("q");
    let accept = app.quit_confirmation.as_ref().unwrap().accept;
    app.mouse(MouseEventKind::Down(MouseButton::Left), accept.x, accept.y);
    app.mouse(MouseEventKind::Up(MouseButton::Left), accept.x, accept.y);
    assert!(!app.quit);
    assert_eq!(app.editor.text(), "draft");
    app.key(code(CrosstermKeyCode::Esc));
    assert!(app.quit_confirmation.is_none());
    type_text(&mut app, " q");
    screen(&mut app, 40, 22);
    app.terminal_resized();
    app.key(key('q'));
    assert!(!app.quit, "resize invalidated the old accept cell");
    screen(&mut app, 40, 22);
    app.key(key('q'));
    assert!(app.quit);
}

#[test]
fn kill_pointer_requires_a_matching_gesture_and_live_geometry() {
    let mut app = app();
    app.key(key(' '));
    app.key(key('a'));
    app.key(key('k'));
    screen(&mut app, 40, 12);
    let button = app.quit_confirmation.as_ref().unwrap().accept;
    let left = MouseButton::Left;
    app.mouse(MouseEventKind::Up(left), button.x, button.y);
    app.mouse(MouseEventKind::Down(left), button.x, button.y);
    app.mouse(MouseEventKind::Drag(left), 0, 0);
    app.mouse(MouseEventKind::Drag(left), button.x, button.y);
    app.mouse(MouseEventKind::Up(left), button.x, button.y);
    assert!(app.pending.is_none(), "dragging out canceled the press");
    app.mouse(MouseEventKind::Down(left), button.x, button.y);
    app.terminal_resized();
    screen(&mut app, 40, 12);
    app.mouse(MouseEventKind::Up(left), button.x, button.y);
    assert!(app.pending.is_none(), "resize canceled even identical hits");
    app.mouse(MouseEventKind::Down(left), button.x, button.y);
    app.mouse(MouseEventKind::Up(left), button.x, button.y);
    assert!(matches!(
        app.pending,
        Some(Work::Stop {
            mode: StopMode::Kill,
            ..
        })
    ));
    app.mouse(MouseEventKind::Up(left), button.x, button.y);
    assert!(app.quit_confirmation.is_none());
}

#[test]
fn confirmation_without_room_for_all_words_cannot_accept() {
    let mut app = app();
    app.agents[0].name = "紛らわしい名前".repeat(6) + "\u{1b}";
    app.key(key(' '));
    app.key(key('a'));
    app.key(key('k'));
    for (width, height) in [(18, 5), (0, 0), (1, 1)] {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|f| app.draw_quit_confirmation(f, f.area()))
            .unwrap();
        assert!(app.quit_confirmation.as_ref().unwrap().accept.is_empty());
        app.key(code(CrosstermKeyCode::Enter));
        assert!(app.pending.is_none());
    }
    app.key(code(CrosstermKeyCode::Esc));
    assert!(app.quit_confirmation.is_none());
}

#[test]
fn a_confirmation_cannot_reuse_an_accept_after_shrinking_the_view() {
    let mut app = app();
    app.agents[0].name = "a".repeat(34);
    // Render the actual shell first so the compact tag on the review
    // is exactly what the owner saw when opening it.
    screen(&mut app, 40, 22);
    app.key(key(' '));
    app.key(key('a'));
    app.key(key('k'));
    // Find the minimum height at which all context and buttons fit.
    let height = (5..22)
        .find(|h| {
            let mut terminal = Terminal::new(TestBackend::new(40, *h)).unwrap();
            terminal
                .draw(|f| app.draw_quit_confirmation(f, f.area()))
                .unwrap();
            !app.quit_confirmation.as_ref().unwrap().accept.is_empty()
        })
        .unwrap();
    let mut terminal = Terminal::new(TestBackend::new(40, height)).unwrap();
    terminal
        .draw(|f| app.draw_quit_confirmation(f, f.area()))
        .unwrap();
    assert!(!app.quit_confirmation.as_ref().unwrap().accept.is_empty());
    let text = screen(&mut app, 40, height - 1);
    assert!(text.contains("Resize or Esc to cancel"), "{text}");
    assert!(app.quit_confirmation.as_ref().unwrap().accept.is_empty());
    app.key(code(CrosstermKeyCode::Enter));
    assert!(app.pending.is_none());
}

#[test]
fn attach_phase_changes_invalidate_quit_context_before_keyboard_or_pointer_accept() {
    for pointer in [false, true] {
        let mut app = app();
        app.start_action(HostAction::Attach("agent-a".into()));
        app.selected = Some("agent-b".into());
        type_text(&mut app, " q");
        let text = screen(&mut app, 40, 12);
        assert!(text.contains("Attach to agent-a: queued locally"), "{text}");
        assert!(text.contains("drops the unsent request."), "{text}");
        let hit = app.quit_confirmation.as_ref().unwrap().accept;
        let left = MouseButton::Left;
        if pointer {
            app.mouse(MouseEventKind::Down(left), hit.x, hit.y);
        }
        app.action.as_mut().unwrap().request = None;
        if pointer {
            app.mouse(MouseEventKind::Up(left), hit.x, hit.y);
        } else {
            app.key(key('q'));
        }
        assert!(!app.quit);
        let text = screen(&mut app, 58, 12);
        assert!(
            text.contains("Attach to agent-a: handoff unconfirmed"),
            "{text}"
        );
        app.action.as_mut().unwrap().ready = true;
        app.key(key('q'));
        assert!(
            !app.quit,
            "a dispatch-to-ready transition also clears the hit"
        );
        let text = screen(&mut app, 58, 12);
        assert!(
            text.contains("Attach to agent-a: handback unconfirmed"),
            "{text}"
        );
        app.key(key('q'));
        assert!(app.quit && app.pending.is_none());
        assert!(app.action.as_ref().unwrap().ready);
    }
}

#[test]
fn quit_cannot_accept_on_typed_repeat_and_defers_to_a_panel() {
    let mut app = nested_app();
    type_text(&mut app, " ");
    screen(&mut app, 54, 28);
    app.key(repeat(CrosstermKeyCode::Char('q')));
    assert!(!app.quit);
    app.begin_panel("director".into(), "panel", "");
    assert!(app.panels.active());
    assert!(app.quit_confirmation.is_none());
    type_text(&mut app, " q");
    assert!(!app.quit && app.quit_confirmation.is_none());
}

#[test]
fn help_is_contextual_and_the_footer_points_to_it_outside_typing() {
    let mut app = app();
    app.link.state = Link::Up;
    for width in [40, 100] {
        let text = screen(&mut app, width, 22);
        assert_eq!(text.lines().last().unwrap().trim_end(), "? keys");
    }
    app.key(key('i'));
    for width in [40, 100] {
        let text = screen(&mut app, width, 22);
        let footer = text.lines().last().unwrap();
        for want in ["INSERT", "Enter send", "Esc normal"] {
            assert!(footer.contains(want), "{footer}");
        }
        for removed in ["? keys", "Space commands", "follow-up"] {
            assert!(!footer.contains(removed), "{footer}");
        }
    }
    app.key(key('?'));
    assert!(!app.help && app.editor.text().ends_with('?'));
    app.focus = Focus::Transcript;
    app.key(key('?'));
    let text = screen(&mut app, 40, 22);
    for want in [
        "? · Transcript",
        "Ctrl+c",
        "Interrupt this agent",
        "Step through blocks",
        "Previous focus",
    ] {
        assert!(
            text.to_lowercase().contains(&want.to_lowercase()),
            "missing {want}: {text}"
        );
    }
    assert!(
        !text.contains("Refresh") && !text.contains("Decline request"),
        "{text}"
    );
    app.key(key('i'));
    assert!(app.help && app.focus == Focus::Transcript);
    app.key(key(' '));
    assert!(!app.help && leader_menu(&app) == Some(LeaderMenu::Root));
    app.key(code(CrosstermKeyCode::Esc));
    app.focus = Focus::Board;
    app.key(key('?'));
    let text = screen(&mut app, 40, 22);
    assert!(
        text.contains("? · Boards") && text.contains("Refresh"),
        "{text}"
    );
    assert!(!text.contains("Interrupt this agent"), "{text}");
}

#[test]
fn thinking_gray_reaches_terminal_cells_and_avoids_the_themed_ansi_slot() {
    use demi_render::model::{Item, ItemBody};

    for expanded in [false, true] {
        for focused in [false, true] {
            let mut app = App {
                transcript: TranscriptState {
                    view: TranscriptView::new(vec![Item {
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
                app.transcript.view.expanded.insert(0);
            }
            app.transcript.view.focused = focused.then_some(0);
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
            ratatui::backend::CrosstermBackend::new(&mut ansi)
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
            ToolKind::Other,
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
            vec![ToolOut::Terminal("error[E0308]: mismatched types".into())],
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
        link: LinkState {
            connected: true,
            ..LinkState::default()
        },
        transcript: TranscriptState {
            view: TranscriptView::new(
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
    app.link.state = Link::Up;
    app.transcript.agent = app.selected.clone();
    app.chat.all_activity = true;
    app.transcript.view.expanded.insert(4);
    app.transcript.view.focused = Some(5);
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
        "bash ◐ cargo test",
        "$0.31",
    ] {
        assert!(text.contains(want), "{want}: {text}");
    }
    // The chat body keeps terminal defaults; header pills deliberately use the
    // theme palette (including RGB) and are covered by the pill-style test.
    let body = app.hit_rects.transcript_inner;
    for y in body.top()..body.bottom() {
        for x in body.left()..body.right() {
            let cell = &buffer[(x, y)];
            assert_eq!(cell.bg, Color::Reset, "background on {:?}", cell.symbol());
            assert!(
                !matches!(cell.fg, Color::Rgb(..)),
                "RGB on {:?}",
                cell.symbol()
            );
        }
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
        transcript: TranscriptState {
            agent: Some("director".into()),
            view: TranscriptView::new(items),
            ..TranscriptState::default()
        },
        link: LinkState {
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
    let body = app.hit_rects.transcript_inner;
    for y in body.top()..body.bottom() {
        for x in body.left()..body.right() {
            assert_eq!(
                terminal.backend().buffer()[(x, y)].bg,
                Color::Reset,
                "transcript background at {x},{y}"
            );
        }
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
            app.command_lane = sync::CommandLane::Owner;
            app.complete(Completion::Stopped {
                id: "agent-a".into(),
                mode,
                before: Some(before),
                result: Ok(lifecycle.clone()),
            });
            assert_eq!(
                app.notice_text(),
                format!("{verb} agent-a changed nothing: it is rate-limited")
            );
            assert!(!app.mutation_pending());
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
        app.command_lane = sync::CommandLane::Owner;
        app.dirty = false;
        app.complete(Completion::Stopped {
            id: "agent-a".into(),
            mode,
            before,
            result,
        });
        assert_eq!(app.notice_text(), expected);
        assert!(!app.mutation_pending());
        assert!(app.dirty);
    }
}

#[test]
fn lifecycle_keys_confirm_kill_and_report_immediate_park_and_tree_resume() {
    let (events, rx) = mpsc::channel();
    let worker = Worker::start(FakeHost {
        events,
        subscribe_gate: None,
        send_gate: Default::default(),
        send_error: None,
    })
    .unwrap();
    let mut app = app();
    app.link.state = Link::Up; // Keep the injected registry rows during the receipt waits.

    app.key(key(' '));
    app.key(key('a'));
    app.key(key('k'));
    screen(&mut app, 40, 12);
    app.key(code(CrosstermKeyCode::Enter));
    pump_until(&mut app, &worker, |a| !a.mutation_pending());
    assert_eq!(app.notice_text(), "Killed agent-a");
    app.agents[0].lifecycle = Lifecycle::Running;
    app.command_lane = sync::CommandLane::Owner;
    app.key(key(' '));
    app.key(key('a'));
    app.key(key('p'));
    assert!(app.quit_confirmation.is_none());
    assert!(app.notice_text().contains("Another action is in progress"));
    assert!(app.pending.is_none());
    app.command_lane = sync::CommandLane::Idle;
    assert_eq!(rx.try_iter().filter(|e| *e == "stop").count(), 1);
    assert!(!rx.try_iter().any(|e| e == "interrupt"));

    let interrupted = |id: &str, at: u64| {
        let mut r = row(id);
        r.lifecycle = Lifecycle::Interrupted { reason: None };
        r.last_activity = serde_json::from_value(json!({"at": at, "summary": "x"})).unwrap();
        r
    };
    let mut director = interrupted("agent-d", 0);
    director.role = Role::Director;
    let mut limited = interrupted("agent-c", 3);
    limited.lifecycle = Lifecycle::Stopped(StopReason::RateLimited { resets_at: None });
    let mut stopped = interrupted("agent-e", 10);
    stopped.lifecycle = Lifecycle::Stopped(StopReason::User);
    let mut parked = interrupted("agent-f", 11);
    parked.lifecycle = Lifecycle::Parked { auto: None };
    let mut a = interrupted("agent-a", 1);
    a.parent_id = Some(director.id.clone());
    let mut b = interrupted("agent-b", 5);
    b.parent_id = Some(a.id.clone());
    limited.parent_id = Some(a.id.clone());
    stopped.parent_id = Some(director.id.clone());
    parked.parent_id = Some(director.id.clone());
    let peer = interrupted("other-root", 12);
    app.selected = Some(director.id.clone());
    app.agents = vec![a, b, limited, director, stopped, parked, peer];
    type_text(&mut app, " tr");
    assert!(app.quit_confirmation.is_none());
    assert!(matches!(&app.pending, Some(Work::Tree(job))
        if job.operation == TreeOperation::Resume && job.size == 6 && job.targets.iter().map(|(id, _)| id.0.as_str()).eq(["agent-d", "agent-b", "agent-c", "agent-a"])));
    pump_until(&mut app, &worker, |a| {
        !a.mutation_pending() && a.tree_run.is_none()
    });
    assert_eq!(
        app.notice_text(),
        "Resume tree at agent-d: 3 of 6 confirmed, 2 skipped, 1 refused, 0 not confirmed; see Issue details"
    );

    app.selected = Some("agent-e".into());
    type_text(&mut app, " tr");
    assert_eq!(
        app.notice_text(),
        "Resume tree at agent-e: no candidates (1 skipped)",
        "rows: {:?}; link up: {}; host calls: {:?}",
        app.agents.iter().map(|a| &a.id).collect::<Vec<_>>(),
        app.link.state == Link::Up,
        rx.try_iter().collect::<Vec<_>>(),
    );
    assert!(app.pending.is_none());
}

#[test]
fn a_failed_agent_reads_failed_instead_of_its_initial_turn_status() {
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
        link: LinkState {
            connected: true,
            state: Link::Up,
            ..LinkState::default()
        },
        ..App::default()
    };
    let text = screen(&mut app, 140, 28);
    assert!(text.lines().nth(2).unwrap().contains("· failed"), "{text}");
    assert!(!text.contains("starting"), "{text}");
    assert!(
        !text.contains("bad base"),
        "header status omits lifecycle details"
    );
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
    app.commands.insert(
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
fn agent_header_shows_context_cost_and_unknown_values_without_fabricating_zero() {
    let mut agent = row("agent-a");
    agent.usage = serde_json::from_value(json!({
        "input":12345,"output":2000000,"cacheRead":500,"cacheWrite":0,
        "costUsd":1.23456,"at":1,"context":{"window":200000,"percent":36.4}
    }))
    .unwrap();
    let context = header_stats(&agent);
    assert!(
        context.contains("—/200")
            && !context.contains("ctx ")
            && context.contains("36%")
            && context.contains("$1.2346"),
        "{context}"
    );
    assert!(
        !context.contains("↓") && !context.contains("cache"),
        "{context}"
    );
    agent.usage = None;
    let unknown = header_stats(&agent);
    assert!(
        unknown.contains("—/— · —") && !unknown.contains("ctx ") && !unknown.contains("$0"),
        "{unknown}"
    );
}

#[test]
fn agent_header_shows_model_and_thinking_on_the_recipient_line() {
    let mut agent = row("scout");
    agent.model = Some("openai-codex/gpt-6-luna".into());
    agent.thinking = Some("xhigh".into());
    agent.jj_workspace = Some("demi-scout".into());
    agent.cwd = "/tmp/project".into();
    let [nav, address, usage, workspace] = header_lines(&agent, 120);
    assert!(nav.contains("Desk") && !nav.contains("xhigh"), "{nav}");
    assert!(
        address.starts_with("To scout  openai-codex/gpt-6-luna:xhigh"),
        "{address}"
    );
    assert!(!usage.contains("ws:"));
    assert_eq!(workspace, "ws:demi-scout@ · /tmp/project");
    agent.thinking = None;
    assert!(header_lines(&agent, 120)[1].contains("gpt-6-luna:—"));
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
    let wide = &header_lines(&agent, 80)[2];
    assert!(
        wide.contains("2 files +42 -7") && !wide.contains("diff "),
        "{wide}"
    );
    assert!(
        wide.contains("workspace stale") && !wide.contains("cache"),
        "{wide}"
    );
    let narrow = &header_lines(&agent, 40)[2];
    assert!(narrow.contains("stale"), "{narrow}");
    let usage = agent.usage.as_ref().unwrap();
    assert_eq!((usage.cache_read, usage.cache_write), (9876543, 123456789));
}

#[test]
fn worker_location_keeps_workspace_and_useful_path_suffix_below_routing() {
    let mut app = nested_app();
    app.popup.home = Some("/home/alex".into());
    app.selected = Some("worker-1".into());
    let worker = &mut app.agents[1];
    worker.jj_workspace = Some("implementation-01".into());
    worker.workspace_id = Some("ignored-id".into());
    worker.cwd = "/home/alex/code/very-long-folder/项目/subproject".into();
    for (width, expected) in [
        (
            120,
            "ws:implementation-01@ · ~/code/very-long-folder/项目/subproject",
        ),
        (38, "ws:implementation-01@ · …目/subproject"),
    ] {
        let screen = screen(&mut app, width, 24);
        let lines: Vec<_> = screen.lines().collect();
        assert!(
            lines[..2].iter().any(|line| line.contains("To worker-1")),
            "{screen}"
        );
        // screen() exposes the continuation cells of double-width glyphs.
        let displayed = lines
            .iter()
            .find(|line| line.starts_with("ws:"))
            .unwrap()
            .trim_end()
            .replace("项 ", "项")
            .replace("目 ", "目");
        assert_eq!(displayed, expected, "{screen}");
    }
    for (cwd, expected) in [
        ("/home/alex", "~"),
        ("/home/alexandra/repo", "/home/alexandra/repo"),
        ("/home/alex/../shared", "/home/alex/../shared"),
        ("/srv/repo", "/srv/repo"),
    ] {
        app.agents[1].cwd = cwd.into();
        let screen = screen(&mut app, 120, 24);
        assert_eq!(
            screen
                .lines()
                .find(|line| line.starts_with("ws:"))
                .unwrap()
                .trim_end(),
            format!("ws:implementation-01@ · {expected}")
        );
    }
    app.agents[1].cwd.clear();
    app.agents[1].workspace_id = None;
    app.agents[1].jj_workspace = None;
    screen(&mut app, 120, 24);
    assert_eq!(
        app.hit_rects.transcript_inner.y,
        app.chat_header.height().unwrap()
    );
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
    assert!(!rendered.contains("ws:"), "{rendered}");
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
        type_text(&mut app, &format!("/{name} "));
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
            "the draft is retained while only the picker is loading"
        );
        assert_eq!(app.editor.text(), format!("/{name} "));
    }

    // A prompt-forwarding command takes arguments as usual.
    let mut app = slash_app();
    app.commands
        .insert("agent-a".into(), commands(&[("review", "prompt")]));
    type_text(&mut app, "/review ");
    assert!(app.pending.is_none());
    assert!(screen(&mut app, 120, 30).contains("/review"));
}

#[test]
fn leader_cycles_thinking_and_shift_tab_visits_previous_focus() {
    let mut app = app();
    app.editor.set_text("draft");
    // A real draft revision can reach any u64 value; None must not alias one.
    app.editor_revision = u64::MAX;
    app.focus = Focus::Input;
    app.key(KeyEvent::new(
        CrosstermKeyCode::BackTab,
        KeyModifiers::SHIFT,
    ));
    assert_eq!(app.focus, Focus::Projects);
    assert!(
        app.pending.is_none(),
        "focus travel must never configure the model"
    );
    app.focus = Focus::Transcript;
    type_text(&mut app, " ct");
    assert!(matches!(
        app.pending.take(),
        Some(Work::Models {
            cycle: true,
            revision: None,
            ..
        })
    ));

    let models: ModelsResult = serde_json::from_value(json!({"models":[],
        "thinkingLevels":["off","low","high"],"thinking":"high"}))
    .unwrap();
    // The Models completion releases the load before it queues Configure.
    app.command_lane = sync::CommandLane::Owner;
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
    app.command_lane = sync::CommandLane::Idle;
    app.complete(Completion::Configured {
        id: "agent-a".into(),
        result: Ok(serde_json::from_value(json!({"thinking":"off"})).unwrap()),
    });
    assert_eq!(app.editor.text(), "draft");
    assert_eq!(app.editor_revision, u64::MAX);
}

#[test]
fn clicking_the_message_panes_focuses_input_or_transcript() {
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

fn prefix_ranked_models() -> ModelsResult {
    serde_json::from_value(json!({
        "models": [
            {"provider":"openai","id":"gpt-6-base","name":"GPT-6 Base","reasoning":true},
            {"provider":"openai","id":"gpt-6-basic","name":"GPT-6 Basic","reasoning":true},
            {"provider":"openai","id":"gpt-6-sol","name":"GPT-6 Sol","reasoning":true}
        ],
        "currentModel":"openai/gpt-6-base",
        "thinkingLevels":["off","low","high"],
        "thinking":"high"
    }))
    .unwrap()
}

fn open_picker(app: &mut App, name: &str, models: ModelsResult) -> u64 {
    type_text(app, &format!("/{name} "));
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
fn in_flight_model_typeahead_fuzzy_ranks_id_token_prefix_and_no_match_enter_is_safe() {
    let mut app = slash_app();
    type_text(&mut app, "/model ");
    let Some(Work::Models {
        id,
        kind: PickerKind::Model,
        revision: Some(revision),
        cycle: false,
    }) = app.pending.take()
    else {
        panic!("space starts scoped model discovery");
    };
    app.command_lane = sync::CommandLane::Owner;
    app.key(key('s'));
    app.key(code(CrosstermKeyCode::Enter));
    assert!(
        app.pending.is_none(),
        "Enter waits for the picker, not configure"
    );
    assert!(app.mutation_pending());
    app.complete(Completion::Models {
        id,
        kind: PickerKind::Model,
        revision: Some(revision),
        cycle: false,
        result: Ok(prefix_ranked_models()),
    });
    let picker = app.popup.picker.as_ref().expect("typed query opens picker");
    assert_eq!(picker.query, "s");
    assert_eq!(picker.options[0].value, "openai/gpt-6-sol");
    assert_eq!(picker.options[1].value, "openai/gpt-6-base");
    assert_eq!(picker.options[2].value, "openai/gpt-6-basic");

    type_text(&mut app, "zzz");
    assert!(app.popup.picker.as_ref().unwrap().options.is_empty());
    let rendered = screen(&mut app, 120, 30);
    assert!(rendered.contains("No matching models"), "{rendered}");
    app.key(code(CrosstermKeyCode::Enter));
    assert!(
        app.popup.picker.is_some(),
        "no-match Enter keeps search editable"
    );
    assert!(app.pending.is_none(), "no-match Enter queues no configure");

    for _ in 0..3 {
        app.key(code(CrosstermKeyCode::Backspace));
    }
    let picker = app.popup.picker.as_ref().unwrap();
    assert_eq!(picker.query, "s");
    assert_eq!(picker.options[0].value, "openai/gpt-6-sol");
    app.key(code(CrosstermKeyCode::Down));
    assert_eq!(app.popup.picker.as_ref().unwrap().index, 1);
    app.key(code(CrosstermKeyCode::Up));
    assert_eq!(app.popup.picker.as_ref().unwrap().index, 0);
    app.key(code(CrosstermKeyCode::Enter));
    assert!(matches!(app.pending.take(), Some(Work::Configure {
        model: Some(model), thinking: None, ..
    }) if model == "openai/gpt-6-sol"));
}

#[test]
fn model_picker_ranks_an_exact_id_or_value_before_an_earlier_variant() {
    let models: ModelsResult = serde_json::from_value(json!({
        "models":[
            {"provider":"openai","id":"gpt-6-base"},
            {"provider":"openai","id":"gpt-6-sol-mini"},
            {"provider":"openai","id":"gpt-6-sol"}
        ],
        "currentModel":"openai/gpt-6-sol-mini",
        "thinkingLevels":[]
    }))
    .unwrap();
    let mut picker = Picker::new(
        "agent-a".into(),
        PickerKind::Model,
        models,
        String::new(),
        0,
    );
    for query in ["gpt-6-sol", "OPENAI/gpt-6-sol"] {
        picker.set_query(query.into());
        assert_eq!(picker.options.len(), 2);
        assert_eq!(picker.options[picker.index].value, "openai/gpt-6-sol");
    }
    picker.set_query(String::new());
    assert_eq!(picker.options[picker.index].value, "openai/gpt-6-sol-mini");
}

#[test]
fn delayed_model_picker_only_opens_for_its_original_composer() {
    for (focus, help, replace_draft, intervening_event) in [
        (Focus::Transcript, false, false, false),
        (Focus::Inbox, false, false, false),
        (Focus::Input, true, false, false),
        (Focus::Input, false, true, false),
        (Focus::Transcript, false, false, true),
    ] {
        let mut app = slash_app();
        type_text(&mut app, "/model s");
        let Some(Work::Models {
            id,
            kind,
            revision,
            cycle,
        }) = app.pending.take()
        else {
            panic!("space starts scoped model discovery");
        };
        assert!(app.popup.pending_picker.is_some());
        app.focus = focus;
        app.help = help;
        if replace_draft {
            app.editor.set_text("/copy");
            app.editor_revision += 1;
        }
        if intervening_event {
            // As in the event loop, leaving cancels the old intent even if
            // the same composer regains focus before its RPC completes.
            app.reconcile_pending_picker();
            app.focus = Focus::Input;
            app.notice(message::Severity::Info, "unrelated status");
        }
        let draft = app.editor.text();
        app.complete(Completion::Models {
            id,
            kind,
            revision,
            cycle,
            result: Ok(prefix_ranked_models()),
        });
        assert!(app.popup.picker.is_none());
        assert!(app.popup.pending_picker.is_none());
        assert_eq!(app.editor.text(), draft);
        assert_eq!(
            app.notice_text(),
            if intervening_event {
                "unrelated status"
            } else {
                ""
            }
        );
    }
}

#[test]
fn help_owns_escape_even_when_model_discovery_is_pending() {
    let mut app = slash_app();
    type_text(&mut app, "/model ");
    assert!(app.popup.pending_picker.is_some());
    app.help = true;
    app.key(code(CrosstermKeyCode::Esc));
    assert!(!app.help, "Escape closes the active help overlay");
    assert_ne!(app.notice_text(), "Picker closed; draft retained");
}

#[test]
fn model_picker_accepts_pasted_typeahead_before_reply_and_query_submission_seeds_search() {
    let mut app = slash_app();
    type_text(&mut app, "/model ");
    let Some(Work::Models {
        id,
        kind,
        revision,
        cycle,
    }) = app.pending.take()
    else {
        panic!("space starts scoped model discovery");
    };
    app.command_lane = sync::CommandLane::Owner;
    app.paste("sol");
    app.key(code(CrosstermKeyCode::Enter));
    app.complete(Completion::Models {
        id,
        kind,
        revision,
        cycle,
        result: Ok(prefix_ranked_models()),
    });
    assert_eq!(app.popup.picker.as_ref().unwrap().query, "sol");
    assert_eq!(
        app.popup.picker.as_ref().unwrap().options[0].value,
        "openai/gpt-6-sol"
    );

    for (draft, query) in [
        ("/model sol", "sol"),
        ("  /model sol", "sol"),
        ("  /model", ""),
    ] {
        let mut app = slash_app();
        app.paste(draft);
        app.key(code(CrosstermKeyCode::Enter));
        let Some(Work::Models {
            id,
            kind: PickerKind::Model,
            revision,
            cycle: false,
        }) = app.pending.take()
        else {
            panic!("submitted {draft:?} should open a seeded picker, not direct configure");
        };
        app.complete(Completion::Models {
            id,
            kind: PickerKind::Model,
            revision,
            cycle: false,
            result: Ok(prefix_ranked_models()),
        });
        assert_eq!(app.popup.picker.as_ref().unwrap().query, query);
        assert!(app.pending.is_none());
        assert_eq!(app.editor.text(), draft);
    }
}

#[test]
fn escape_cancels_an_in_flight_model_picker_without_losing_the_query() {
    let mut app = slash_app();
    type_text(&mut app, "/model ");
    let Some(Work::Models {
        id,
        kind,
        revision,
        cycle,
    }) = app.pending.take()
    else {
        panic!("space starts scoped model discovery");
    };
    app.key(key('s'));
    let draft = app.editor.text();
    app.key(code(CrosstermKeyCode::Esc));
    assert!(app.popup.pending_picker.is_none());
    assert_eq!(app.editor.text(), draft);
    app.complete(Completion::Models {
        id,
        kind,
        revision,
        cycle,
        result: Ok(prefix_ranked_models()),
    });
    assert!(
        app.popup.picker.is_none(),
        "late discovery cannot reopen a dismissed picker"
    );
    assert_eq!(app.editor.text(), draft);
}

#[test]
fn model_picker_rows_payloads_and_switching_progress_have_distinct_labels() {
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
        app.key(repeat(CrosstermKeyCode::Enter));
        assert!(app.popup.picker.is_some() && app.pending.is_none());
        app.key(code(CrosstermKeyCode::Enter));
        assert!(app.popup.picker.is_none());
        let render = screen(&mut app, 120, 30);
        assert!(
            render.contains(&format!("Switching model for agent-a to {status}…")),
            "{render}"
        );
        assert!(app.notice_text().is_empty());
        assert!(matches!(app.pending.take(), Some(Work::Configure {
            id, model: Some(model), thinking: None, revision: sent, conversation_generation: 0,
        }) if id == AgentId::from("agent-a") && model == value && sent == Some(revision)));
        assert_eq!(app.editor.text(), "", "consumed on queue admission");
    }
}

#[test]
fn configure_refusal_remains_readable_after_notice_expires() {
    let mut app = slash_app();
    let id = AgentId::from("agent-a");
    open_picker(&mut app, "model", picker_models());
    app.key(code(CrosstermKeyCode::Enter));
    assert!(matches!(app.pending.take(), Some(Work::Configure { .. })));
    app.paste("new draft");
    app.complete(Completion::Configured {
        id,
        result: Err(OperationError::Refused(format!(
            "{}\nmodel failure tail",
            "provider detail ".repeat(30),
        ))),
    });
    app.expire_message(std::time::Instant::now() + std::time::Duration::from_secs(20));
    assert_eq!(app.notice_text(), "");
    assert_eq!(app.editor.text(), "new draft");
    app.open_issues();
    let top = screen(&mut app, 48, 16);
    assert!(top.contains("Issue: configure agent-a"), "{top}");
    assert!(!top.contains("Check: configure") && !top.contains("model failure tail"));
    for _ in 0..8 {
        app.key(code(CrosstermKeyCode::PageDown));
        screen(&mut app, 48, 16);
    }
    let bottom = screen(&mut app, 48, 16);
    assert!(bottom.contains("model failure tail"), "{bottom}");
    assert!(app.pending.is_none() && !app.mutation_pending());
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
                option.name.as_str(),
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
    app.key(code(CrosstermKeyCode::Up));
    app.key(code(CrosstermKeyCode::Up));
    app.key(code(CrosstermKeyCode::Up));
    assert_eq!(app.popup.picker.as_ref().unwrap().index, 0);
    app.key(code(CrosstermKeyCode::Down));
    app.key(code(CrosstermKeyCode::Enter));
    let render = screen(&mut app, 120, 30);
    assert!(
        render.contains("Setting agent-a thinking to low…"),
        "{render}"
    );
    assert!(app.notice_text().is_empty());
    assert!(matches!(app.pending.take(), Some(Work::Configure {
        id, model: None, thinking: Some(level), revision: sent, conversation_generation: 0,
    }) if id == AgentId::from("agent-a") && level == "low" && sent == Some(revision)));
}

#[test]
fn picker_refuses_its_empty_list_even_when_the_other_kind_has_options() {
    for (name, status) in [
        (
            "model",
            "No Pi scoped models; configure enabledModels in Pi",
        ),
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
        assert!(!app.mutation_pending());
        assert!(
            app.notice_text().starts_with(status),
            "{}",
            app.notice_text()
        );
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
        assert_eq!(app.notice_text(), "Picker closed; draft retained");
    }
}

#[test]
fn picker_configure_completion_never_restores_or_edits_the_draft() {
    for name in ["model", "thinking"] {
        for (changed, success) in [(false, true), (true, true), (false, false), (true, false)] {
            let mut app = slash_app();
            open_picker(&mut app, name, picker_models());
            app.key(code(CrosstermKeyCode::Enter));
            app.pending.take();
            assert!(app.editor.text().is_empty());
            if changed {
                app.key(key('x'));
            }
            let draft = app.editor.text();
            app.complete(Completion::Configured {
                id: "agent-a".into(),
                result: if success {
                    Ok(serde_json::from_value(json!({})).unwrap())
                } else {
                    Err("configure refused".into())
                },
            });
            assert_eq!(app.editor.text(), draft);
            if !success {
                assert!(app.notice_text().contains("configure refused"));
            }
        }
    }
}

#[test]
fn in_flight_model_typeahead_is_live_but_another_agent_cannot_take_the_picker() {
    let mut app = slash_app();
    type_text(&mut app, "/model ");
    let Some(Work::Models {
        id,
        kind,
        revision: Some(revision),
        cycle,
    }) = app.pending.take()
    else {
        panic!("picker load expected");
    };
    app.key(key('x'));
    let draft = app.editor.text();
    app.complete(Completion::Models {
        id,
        kind,
        revision: Some(revision),
        cycle,
        result: Ok(picker_models()),
    });
    let picker = app.popup.picker.as_ref().expect("model query opens live");
    assert_eq!(picker.query, "x");
    assert!(
        picker.options.is_empty(),
        "unmatched query remains editable"
    );
    assert_eq!(app.editor.text(), draft);

    let mut app = slash_app();
    type_text(&mut app, "/model ");
    let Some(Work::Models {
        id,
        kind,
        revision: Some(revision),
        cycle,
    }) = app.pending.take()
    else {
        panic!("picker load expected");
    };
    app.selected = Some("agent-b".into());
    app.sync_editor_agent();
    // A matching numeric revision on another agent is not the same draft.
    app.editor_revision = revision;
    let draft = app.editor.text();
    app.complete(Completion::Models {
        id,
        kind,
        revision: Some(revision),
        cycle,
        result: Ok(picker_models()),
    });
    assert!(app.popup.picker.is_none());
    assert_eq!(app.editor.text(), draft);
}

#[test]
fn thinking_picker_load_rejects_a_different_command() {
    let mut app = slash_app();
    type_text(&mut app, "/thinking ");
    let Some(Work::Models {
        id,
        kind,
        revision: Some(revision),
        cycle,
    }) = app.pending.take()
    else {
        panic!("picker load expected");
    };
    app.editor.set_text("/copy");
    app.editor_revision += 1;
    let draft = app.editor.text();
    app.complete(Completion::Models {
        id,
        kind,
        revision: Some(revision),
        cycle,
        result: Ok(thinking_levels()),
    });
    assert!(app.popup.picker.is_none());
    assert_eq!(app.editor.text(), draft);
}

#[test]
fn typing_thinking_with_an_argument_straight_through_applies_it() {
    // The picker load answers while the owner is still typing.
    let mut app = slash_app();
    type_text(&mut app, "/thinking ");
    let Some(Work::Models { revision, .. }) = app.pending.take() else {
        panic!("space opens the picker");
    };
    type_text(&mut app, "high");
    app.complete(Completion::Models {
        id: "agent-a".into(),
        kind: PickerKind::Thinking,
        revision,
        cycle: false,
        result: Ok(thinking_levels()),
    });
    assert_eq!(app.popup.picker.as_ref().unwrap().query, "high");
    app.key(code(CrosstermKeyCode::Enter));
    assert!(
        matches!(app.pending.take(), Some(Work::Configure { thinking: Some(t), .. }) if t == "high")
    );

    // Enter before the load answers cannot turn the read into a deferred
    // write. The owner must confirm the current draft after it finishes.
    let mut app = slash_app();
    type_text(&mut app, "/thinking ");
    let Some(Work::Models { revision, .. }) = app.pending.take() else {
        panic!("space opens the picker");
    };
    app.command_lane = sync::CommandLane::Owner;
    type_text(&mut app, "high");
    app.key(code(CrosstermKeyCode::Enter));
    assert!(app.pending.is_none(), "one action at a time");
    assert!(app.notice_text().contains("press Enter again"));
    app.command_lane = sync::CommandLane::Idle;
    app.complete(Completion::Models {
        id: "agent-a".into(),
        kind: PickerKind::Thinking,
        revision,
        cycle: false,
        result: Ok(thinking_levels()),
    });
    assert_eq!(app.popup.picker.as_ref().unwrap().query, "high");
    assert!(app.pending.is_none());
    assert_eq!(app.editor.text(), "/thinking high");
    app.key(code(CrosstermKeyCode::Enter));
    assert!(
        matches!(app.pending.take(), Some(Work::Configure { thinking: Some(t), .. }) if t == "high")
    );
}

#[test]
fn bare_picker_enter_buffers_filter_text_without_creating_a_command_argument() {
    for name in ["thinking", "model"] {
        for pasted in [false, true] {
            let mut app = slash_app();
            type_text(&mut app, &format!("/{name}"));
            app.key(code(CrosstermKeyCode::Enter));
            let Some(Work::Models {
                id,
                kind,
                revision,
                cycle,
            }) = app.pending.take()
            else {
                panic!("expected selector read");
            };
            if pasted {
                app.paste("hi");
            } else {
                type_text(&mut app, "hi");
            }
            app.reconcile_pending_picker();
            app.complete(Completion::Models {
                id,
                kind,
                revision,
                cycle,
                result: Ok(picker_models()),
            });
            assert_eq!(app.popup.picker.as_ref().unwrap().query, "hi");
            app.key(code(CrosstermKeyCode::Esc));
            assert_eq!(app.editor.text(), format!("/{name}"));
            assert!(app.pending.is_none());
        }
    }
}

#[test]
fn abandoned_or_unavailable_thinking_search_never_becomes_a_direct_argument() {
    use CrosstermKeyCode::*;
    for cancel in [true, false] {
        let mut app = slash_app();
        type_text(&mut app, "/thinking");
        app.key(code(Enter));
        let Some(Work::Models {
            id,
            kind,
            revision,
            cycle,
        }) = app.pending.take()
        else {
            panic!("expected thinking read");
        };
        app.command_lane = sync::CommandLane::Owner;
        app.paste("high");
        if cancel {
            app.key(repeat(Esc));
            assert!(app.popup.pending_picker.is_some());
            app.key(code(Esc));
            app.key(repeat(Esc));
            assert!(app.editor.is_inserting());
            assert!(app.popup.pending_picker.is_none());
        }
        app.complete(Completion::Models {
            id,
            kind,
            revision,
            cycle,
            result: if cancel {
                Ok(picker_models())
            } else {
                Err("unavailable".into())
            },
        });
        assert!(app.popup.picker.is_none());
        assert_eq!(app.editor.text(), "/thinking");
        assert!(app.pending.is_none());
    }
}

#[test]
fn thinking_filter_owns_printable_keys_paste_and_arrows_and_confirms_only_a_real_level() {
    use CrosstermKeyCode::*;
    let mut app = slash_app();
    let mut levels = picker_models();
    levels.thinking_levels = ["off", "xhigh", "high", "medium"].map(str::to_owned).into();
    levels.thinking = Some("medium".into());
    let revision = open_picker(&mut app, "thinking", levels);
    let page = screen(&mut app, 40, 22);
    assert!(
        page.contains("Type to filter") && page.contains("› medium"),
        "{page}"
    );
    type_text(&mut app, "jk ");
    app.key(ctrl('k'));
    app.key(repeat(Esc));
    app.key(code(Enter));
    assert!(app.pending.is_none());
    let page = screen(&mut app, 40, 22);
    assert!(
        page.contains("Search: jk ")
            && page.contains("No matching levels")
            && page.contains("Backspace edit · Esc back"),
        "{page}"
    );
    assert!(app.leader.is_none());
    app.key(code(Backspace));
    app.key(repeat(Backspace));
    app.key(repeat(Backspace));
    assert!(screen(&mut app, 40, 22).contains("› medium"));
    app.key(KeyEvent::new(Char('H'), KeyModifiers::SHIFT));
    app.paste("i");
    assert!(screen(&mut app, 40, 22).contains("› high"));
    app.key(code(Down));
    assert!(screen(&mut app, 40, 22).contains("› xhigh"));
    app.key(code(Up));
    app.key(repeat(Enter));
    app.key(KeyEvent::new(Enter, KeyModifiers::ALT));
    assert!(app.pending.is_none());
    assert_eq!(app.editor.text(), "/thinking ");
    app.key(code(Enter));
    assert!(matches!(app.pending.take(), Some(Work::Configure {
        id, model: None, thinking: Some(level), revision: Some(sent), ..
    }) if id.0 == "agent-a" && level == "high" && sent == revision));
    assert!(app.editor.text().is_empty());
}

#[test]
fn submitted_thinking_argument_remains_an_explicit_command() {
    let mut app = slash_app();
    app.paste("/thinking high");
    app.key(code(CrosstermKeyCode::Enter));
    assert!(matches!(app.pending.take(), Some(Work::Configure {
        model: None, thinking: Some(level), ..
    }) if level == "high"));
    assert!(app.popup.picker.is_none() && app.popup.pending_picker.is_none());
}

#[test]
fn escape_abandons_thinking_picker_without_submitting() {
    for args in ["", "high"] {
        let mut app = slash_app();
        type_text(&mut app, "/thinking ");
        let Some(Work::Models {
            id,
            revision,
            kind,
            cycle,
        }) = app.pending.take()
        else {
            panic!("space requests thinking levels");
        };
        app.command_lane = sync::CommandLane::Owner;
        type_text(&mut app, args);
        if !args.is_empty() {
            app.key(code(CrosstermKeyCode::Enter));
            assert!(app.notice_text().contains("press Enter again"));
        }
        app.key(code(CrosstermKeyCode::Esc));
        app.complete(Completion::Models {
            id,
            revision,
            kind,
            cycle,
            result: Ok(thinking_levels()),
        });
        assert!(app.pending.is_none());
        assert!(app.popup.picker.is_none() && app.popup.pending_picker.is_none());
        assert_eq!(app.editor.text(), format!("/thinking {args}"));
    }
}

#[test]
fn enter_prefers_the_exact_command_and_never_guesses_between_prefixes() {
    let mut app = slash_app();
    app.commands.insert(
        "agent-a".into(),
        commands(&[
            ("copy-diff", "prompt"),
            ("commit", "prompt"),
            ("copy", "copy"),
        ]),
    );
    type_text(&mut app, "/copy");
    app.key(repeat(CrosstermKeyCode::Enter));
    assert!(app.pending.is_none());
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
    app.command_lane = sync::CommandLane::Idle;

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
fn forwarded_slash_command_with_arguments_is_consumed_only_on_receipt() {
    let mut app = slash_app();
    app.commands
        .insert("agent-a".into(), commands(&[("review", "prompt")]));
    type_text(&mut app, "/review keep the plan");
    app.command_lane = sync::CommandLane::Owner;
    app.key(code(CrosstermKeyCode::Enter));
    assert!(app.pending.is_none());
    assert_eq!(app.editor.text(), "/review keep the plan");
    assert!(app.notice_text().contains("in progress"));

    app.command_lane = sync::CommandLane::Idle;
    app.key(code(CrosstermKeyCode::Enter));
    let (key, submission) = dispatch_queued_send(&mut app);
    assert!(submission.catalogued_prompt);
    assert_eq!(submission.text, "/review keep the plan");
    assert_eq!(app.editor.text(), submission.text);
    app.complete_receipt(Receipt::Sent {
        key,
        id: submission.id,
        result: Ok(Disposition::Queued),
    });
    assert!(app.editor.text().is_empty());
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
fn popup_clicks_keep_typing_focus() {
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
}

#[test]
fn up_recalls_messages_sent_to_this_agent_and_down_returns_to_empty() {
    let mut app = app();
    app.focus = Focus::Input;
    for text in ["first", "second"] {
        app.editor.set_text(text);
        app.editor_revision += 1;
        app.key(code(CrosstermKeyCode::Enter));
        assert!(matches!(app.pending.take(), Some(Work::Send(_))));
        app.command_lane = sync::CommandLane::Idle;
        app.editor = Editor::default();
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
    app.notice(message::Severity::Warning, "status text");
    let mut terminal = Terminal::new(TestBackend::new(120, 20)).unwrap();
    terminal.draw(|f| app.draw(f)).unwrap();
    let buffer = terminal.backend().buffer();
    let footer = 19;
    let x = row_text(buffer, footer).find('?').unwrap() as u16;
    let cell = &buffer[(x, footer)];
    assert_eq!(cell.symbol(), "?");
    assert_eq!(
        cell.fg,
        Color::Reset,
        "light themes render dark gray near-white"
    );
    assert!(cell.modifier.contains(Modifier::DIM));
}

#[test]
fn agent_layout_maps_header_widgets_and_input_across_the_full_width() {
    let agent = || {
        agent(
            "agent-a",
            json!({"state":"running"}),
            "thinking",
            json!({
                "extensionStatus":{"status":"STATUS-AREA"},
                "widgets":[{"key":"above","lines":["ABOVE-AREA"],"placement":"above_editor"},
                           {"key":"below","lines":["BELOW-AREA"],"placement":"below_editor"}]}),
        )
    };

    let mut normal = app();
    normal.agents[0] = agent();
    normal.focus = Focus::Transcript;
    let rendered = screen(&mut normal, 120, 30);
    assert_eq!(normal.hit_rects.transcript_inner.x, 1);
    assert_eq!(normal.hit_rects.transcript_inner.width, 118);
    assert_eq!(normal.hit_rects.input_rect.x, 0);
    assert_eq!(normal.hit_rects.input_rect.width, 120);
    let rows: Vec<_> = rendered.lines().collect();
    assert!(
        rows[1].contains("To agent-a"),
        "agent header row: {}",
        rows[1]
    );
    assert!(
        rows[normal.hit_rects.input_rect.y as usize - 1].contains("ABOVE-AREA"),
        "above input: {}",
        rows[normal.hit_rects.input_rect.y as usize - 1]
    );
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

    let mut narrow = app();
    narrow.agents[0] = agent();
    let rendered = screen(&mut narrow, 40, 30);
    assert_eq!(narrow.hit_rects.transcript_inner.x, 1);
    assert_eq!(narrow.hit_rects.transcript_inner.width, 38);
    assert_eq!(narrow.hit_rects.input_rect.x, 0);
    assert_eq!(narrow.hit_rects.input_rect.width, 40);
    assert!(rendered.contains("agent-a"), "narrow header: {rendered}");
    assert!(rendered.contains("ABOVE-AREA") && rendered.contains("BELOW-AREA"));

    let mut inbox = app();
    inbox.agents[0] = agent();
    inbox.inbox.requests = vec![text_request("A", "agent-a")];
    inbox.open_inbox();
    let rendered = screen(&mut inbox, 60, 30);
    assert!(inbox.hit_rects.input_rect.is_empty());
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
fn unattributed_native_rows_are_visible_without_promising_an_owner_receipt() {
    let mut app = app();
    app.agents[0].queued =
        vec![serde_json::from_value(json!({"text":"unconfirmed","followUp":true})).unwrap()];
    let rendered = screen(&mut app, 100, 26);
    assert!(
        rendered.contains("Follow-up (sender unknown): unconfirmed"),
        "{rendered}"
    );
    assert!(!rendered.contains("edit your queued messages"));
}

#[test]
fn queue_widgets_and_extension_status_render_around_the_input_like_pi() {
    let mut app = app();
    app.agents[0] = agent(
        "agent-a",
        json!({"state":"running"}),
        "thinking",
        json!({
        "extensionStatus":{"mcp":"\u{1b}[32m2 servers\u{1b}[0m","todo":"3 open"},
        "widgets":[{"key":"plan","lines":["PLAN-ABOVE"],"placement":"above_editor"},
                   {"key":"tips","lines":["TIP-BELOW"],"placement":"below_editor"}],
        "queued":[{"text":"steer me\nsecond line","followUp":false,"origin":"human"},
                  {"text":"result text","followUp":true,"origin":"demi"},
                  {"text":"worker one","followUp":false,"origin":"agent"},
                  {"text":"worker two","followUp":false,"origin":"agent"}]}),
    );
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
    assert!(row("3 open") < row("TIP-BELOW"), "status first: {rendered}");
    assert_eq!(row("2 servers"), 29);
    assert!(rendered.lines().last().unwrap().ends_with("2 servers"));
    assert!(!rendered.contains("[32m"), "escapes stripped: {rendered}");
}

#[test]
fn footer_mcp_follows_selection_without_crowding_errors_or_adding_an_editor_row() {
    let mut app = app();
    app.agents[0].extension_status.insert(
        "mcp".into(),
        "\u{1b}[32mMCP ready: 12 tools\u{1b}[0m".into(),
    );
    app.agents[1]
        .extension_status
        .insert("mcp".into(), "MCP offline".into());
    app.agents[0].widgets = serde_json::from_value(json!([
        {"key":"tips","lines":["LOWER-WIDGET"],"placement":"below_editor"}
    ]))
    .unwrap();
    let (_, below) = around_input(&app.agents[0]);
    assert_eq!(
        below,
        vec![Line::from("LOWER-WIDGET")],
        "MCP alone does not add a row"
    );
    app.notice(message::Severity::Info, "Error: draft retained");
    let wide = screen(&mut app, 100, 24);
    assert!(
        !wide.contains("MCP offline") && !wide.contains("[32m"),
        "{wide}"
    );
    let line = wide.lines().last().unwrap();
    assert!(line.ends_with("MCP ready: 12 tools"), "{line}");
    assert!(
        !line.contains("Error: draft retained") && line.starts_with("? keys"),
        "{line}"
    );
    assert!(wide.contains("Error: draft retained"), "{wide}");
    let narrow = screen(&mut app, 32, 24);
    let footer = narrow.lines().last().unwrap();
    assert_eq!(footer.trim_end(), "? keys");
    assert!(!narrow.contains("MCP ready"), "{narrow}");

    app.selected = Some("agent-b".into());
    let wide = screen(&mut app, 100, 24);
    assert!(
        wide.lines().last().unwrap().ends_with("MCP offline"),
        "{wide}"
    );
    assert!(!wide.contains("MCP ready"), "{wide}");
}

#[test]
fn alt_up_repeat_tails_cannot_take_another_queue_or_escape_a_modal() {
    use CrosstermKeyCode::{Esc, Up};
    use KeyEventKind::{Press, Release, Repeat};
    let alt_up = |kind| KeyEvent::new_with_kind(Up, KeyModifiers::ALT, kind);
    for first in [Press, Repeat] {
        let mut app = app();
        for agent in &mut app.agents {
            agent.queued.push(QueuedMessage {
                text: agent.name.clone(),
                follow_up: false,
                origin: Some(Origin::Human),
            });
        }
        app.key(KeyEvent::new(Up, KeyModifiers::CONTROL | KeyModifiers::ALT));
        app.key(alt_up(Repeat)); // Ctrl released while still holding Up.
        assert!(app.pending.is_none(), "modifier drift is not a tap");
        app.key(alt_up(Release));

        app.key(key('?'));
        app.key(alt_up(first));
        app.key(code(Esc));
        app.key(alt_up(Repeat));
        assert!(!app.help && app.pending.is_none());

        app.key(alt_up(Release));
        assert!(app.pending.is_none());
        app.key(alt_up(first));
        let Some(Work::Dequeue(id)) = app.pending.take() else {
            panic!("expected one {first:?} take-back");
        };
        assert_eq!(id, AgentId::from("agent-a"));
        app.complete(Completion::Dequeued {
            id,
            result: Ok(Default::default()),
        });
        app.selected = Some("agent-b".into());
        app.key(alt_up(Repeat));
        assert!(app.pending.is_none(), "a hold can't follow the new target");

        // An explicit new Press is sufficient even without a Release.
        app.key(alt_up(Press));
        assert!(
            matches!(app.pending, Some(Work::Dequeue(ref id)) if id == &AgentId::from("agent-b"))
        );
    }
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
        result: Ok(demi_protocol::daemon::InterruptResult {
            cleared: vec!["one".into(), "two".into()],
            ..Default::default()
        }),
    });
    assert_eq!(app.editor.text(), "one\n\ntwo\n\ntyping");
    assert!(
        app.notice_text().contains("2 queued message(s)"),
        "{}",
        app.notice_text()
    );

    app.focus = Focus::Transcript;
    app.key(KeyEvent::new(CrosstermKeyCode::Up, KeyModifiers::ALT));
    assert!(
        matches!(app.pending.take(), Some(Work::Dequeue(_))),
        "works outside the composer too"
    );
    app.complete(Completion::Dequeued {
        id: "agent-a".into(),
        result: Ok(Default::default()),
    });
    assert!(
        app.notice_text().contains("Nothing of yours is queued"),
        "{}",
        app.notice_text()
    );

    // Only Demi's pushes and agents' messages queued: no clear_queue round
    // trip that would just requeue them.
    app.agents[0].queued = vec![
        serde_json::from_value(json!({"text":"worker result","followUp":true,"origin":"demi"}))
            .unwrap(),
        serde_json::from_value(json!({"text":"capacity?","followUp":false,"origin":"agent"}))
            .unwrap(),
    ];
    app.key(KeyEvent::new(CrosstermKeyCode::Up, KeyModifiers::ALT));
    assert!(app.pending.is_none());
    assert!(
        app.notice_text().contains("Nothing of yours is queued"),
        "{}",
        app.notice_text()
    );
}

#[test]
fn a_short_pane_keeps_the_input_and_the_status_line() {
    let mut app = app();
    app.agents[0] = agent(
        "agent-a",
        json!({"state":"running"}),
        "thinking",
        json!({
        "extensionStatus":{"other":"STATUS-LINE"},
        "widgets":[{"key":"big","lines":["W1","W2","W3","W4","W5","W6"],"placement":"above_editor"},
                   {"key":"low","lines":["L1","L2","L3","L4"],"placement":"below_editor"}],
        "queued":[{"text":"q1","followUp":true,"origin":"human"}]}),
    );
    app.focus = Focus::Input;
    app.editor.set_text("DRAFT-TEXT");
    let rendered = screen(&mut app, 120, 14);
    assert!(
        rendered.contains("DRAFT-TEXT"),
        "the input keeps a content row: {rendered}"
    );
    assert!(rendered.contains("STATUS-LINE"), "{rendered}");
    assert!(
        app.hit_rects.input_rect.height >= 2,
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
    for dir in [
        "repo/src/a/b",
        "repo/docs",
        "repo/empty",
        "repo/target",
        "home/notes",
    ] {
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

/// Let the current `@` search finish as the event loop's pump would.
fn listed(app: &mut App) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        app.refresh_listings();
        if !matches!(app.at_matches(), Some((_, AtState::Loading))) {
            return;
        }
        assert!(Instant::now() < deadline, "path search never arrived");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn seeded_path_page(paths: &[&str]) -> crate::files::Page {
    crate::files::Page {
        rows: paths
            .iter()
            .map(|path| crate::files::Entry {
                path: (*path).into(),
            })
            .collect(),
        has_self: false,
        needs_choice: paths.len() > 1,
        limited: false,
    }
}

// Seed a deterministic page so navigation tests exercise popup routing without
// depending on background-worker timing.
fn path_navigation_app(root: &std::path::Path, paths: &[&str]) -> App {
    let mut app = at_app(root);
    app.editor.set_text("@");
    app.seed_paths(seeded_path_page(paths));
    app
}

#[test]
fn clipped_path_choices_keep_the_different_branch_and_reject_stale_carets() {
    let root = tempfile::tempdir().unwrap();
    let names = ["repo-east", "repo-west"]
        .map(|repo| format!("~/code/{repo}/very/long/shared/path/with/identical/manifest/file.py"));
    let mut app = path_navigation_app(root.path(), &[&names[0], &names[1]]);
    let shown = screen(&mut app, 40, 22);
    assert!(shown.contains("east") && shown.contains("west"), "{shown}");
    app.key(code(CrosstermKeyCode::Down));
    screen(&mut app, 40, 22);
    assert!(app.path_choice_painted());
    let previous = app.selected.take();
    app.selected = Some("another-recipient".into());
    assert!(!app.path_choice_painted());
    app.selected = previous;
    app.key(code(CrosstermKeyCode::Left));
    assert!(!app.path_choice_painted(), "a move need not edit the text");
    assert_eq!(app.editor.text(), "@");
    assert!(app.pending.is_none());
}

#[test]
fn path_popup_steps_bound_indices_and_only_accept_a_fresh_painted_choice() {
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
        screen(&mut app, 120, 30);
        app.key(code(direction));
        assert_eq!(app.popup.slash_index, expected, "{index} {direction:?}");
        assert!(app.popup.slash_chosen);
        assert_eq!(app.editor.text(), "@");
    }

    let mut app = path_navigation_app(root.path(), &["a", "b", "c"]);
    screen(&mut app, 120, 30);
    app.key(code(CrosstermKeyCode::Enter));
    assert!(app.pending.is_none() && !app.popup.slash_chosen);
    assert_eq!(app.editor.text(), "@", "a bare reference needs a choice");
    for modifiers in [
        KeyModifiers::CONTROL,
        KeyModifiers::ALT | KeyModifiers::SHIFT,
    ] {
        app.key(KeyEvent::new_with_kind(
            CrosstermKeyCode::Down,
            modifiers,
            KeyEventKind::Repeat,
        ));
        assert_eq!(app.popup.slash_index, 0);
        assert!(!app.popup.slash_chosen);
    }
    app.key(KeyEvent::new_with_kind(
        CrosstermKeyCode::Down,
        KeyModifiers::SHIFT,
        KeyEventKind::Repeat,
    ));
    assert_eq!(app.popup.slash_index, 1);
    assert!(app.popup.slash_chosen);
    screen(&mut app, 120, 30);
    app.key(repeat(CrosstermKeyCode::Enter));
    assert_eq!(app.editor.text(), "@", "a held Enter cannot accept");
    app.key(KeyEvent {
        kind: KeyEventKind::Release,
        ..code(CrosstermKeyCode::Enter)
    });
    app.key(code(CrosstermKeyCode::Enter));
    assert_eq!(app.editor.text(), "@b ");
    assert_eq!(app.popup.slash_index, 0);
    assert!(!app.popup.slash_chosen);
    assert!(app.pending.is_none());

    let mut app = path_navigation_app(root.path(), &["a", "b", "c"]);
    screen(&mut app, 120, 30);
    app.key(code(CrosstermKeyCode::Down));
    app.key(KeyEvent::new(CrosstermKeyCode::Enter, KeyModifiers::SHIFT));
    assert_eq!(app.editor.text(), "@\n");
    assert!(app.pending.is_none());
    assert!(!app.popup.slash_chosen);
}

#[test]
fn path_popup_empty_and_loading_keep_wait_escape_and_no_send_behavior() {
    let root = tempfile::tempdir().unwrap();
    for loading in [false, true] {
        let mut app = path_navigation_app(root.path(), &[]);
        if loading {
            app.reset_path_search();
        }
        app.popup.slash_index = 8;
        for direction in [CrosstermKeyCode::Up, CrosstermKeyCode::Down] {
            app.key(code(direction));
            assert_eq!(app.popup.slash_index, 8);
            assert!(!app.popup.slash_chosen);
        }
        app.key(KeyEvent::new(CrosstermKeyCode::Tab, KeyModifiers::SHIFT));
        assert_ne!(
            app.focus,
            Focus::Input,
            "Shift+Tab reverses even while listing paths"
        );
        assert!(!app.path_tab_waiting());
        app.focus = Focus::Input;
        app.key(code(CrosstermKeyCode::Tab));
        assert_eq!(app.path_tab_waiting(), loading);
        assert_eq!(app.editor.text(), "@");
        assert!(app.pending.is_none());
        app.key(code(CrosstermKeyCode::Esc));
        assert!(app.at_query().is_none());
        assert!(app.editor.is_inserting());
        assert_eq!(app.editor.text(), "@");

        let mut app = path_navigation_app(root.path(), &[]);
        if loading {
            app.reset_path_search();
        }
        app.key(code(CrosstermKeyCode::Enter));
        assert!(app.pending.is_none(), "active path completion never sends");
        assert_eq!(app.editor.text(), "@");
    }
}

#[test]
fn active_path_popup_absorbs_up_and_enter_in_multiline_loading_and_empty_queries() {
    let root = tempfile::tempdir().unwrap();
    for loading in [true, false] {
        let mut app = at_app(root.path());
        app.editor.set_text("first\n@slow");
        app.editor_revision += 1;
        if loading {
            app.reset_path_search();
        } else {
            app.seed_paths(crate::files::Page {
                rows: Vec::new(),
                has_self: false,
                needs_choice: false,
                limited: false,
            });
        }
        let text = app.editor.text();
        let cursor = app.editor.cursor_offset();
        app.key(code(CrosstermKeyCode::Up));
        assert_eq!(app.editor.text(), text, "loading={loading}");
        assert_eq!(app.editor.cursor_offset(), cursor, "loading={loading}");
        app.key(code(CrosstermKeyCode::Enter));
        assert!(app.pending.is_none(), "loading={loading}");
        assert_eq!(app.editor.text(), text, "loading={loading}");
        assert_eq!(app.editor.cursor_offset(), cursor, "loading={loading}");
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
    listed(&mut app);
    screen(&mut app, 120, 30);
    app.key(code(CrosstermKeyCode::Tab));
    assert_eq!(app.editor.text(), "see @src/main.rs ");
    listed(&mut app);
    assert!(!screen(&mut app, 120, 30).contains(" Files ·"));

    type_text(&mut app, "@app");
    listed(&mut app);
    screen(&mut app, 120, 30);
    app.key(code(CrosstermKeyCode::Enter));
    assert_eq!(app.editor.text(), "see @src/main.rs @src/app.rs ");
    assert!(app.pending.is_none(), "enter inserted rather than sent");

    type_text(&mut app, "@my no");
    // The space ended the token: no popup, no completion.
    assert!(app.at_query().is_none());
    app.editor.set_text("@\"my no");
    app.editor_revision += 1;
    listed(&mut app);
    screen(&mut app, 120, 30);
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
    screen(&mut app, 120, 30);
    app.key(code(CrosstermKeyCode::Tab));
    assert_eq!(app.editor.text(), "@~/repo/src/main.rs ");

    // A path already anchored at home is inserted as typed.
    type_text(&mut app, "@~/home/notes/to");
    listed(&mut app);
    screen(&mut app, 120, 30);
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
    screen(&mut app, 120, 30);
    app.key(code(CrosstermKeyCode::Tab));
    let repo = root.path().join("repo");
    assert_eq!(
        app.editor.text(),
        format!("@{}/src/a/b/deepname.rs ", repo.display())
    );
}

#[test]
fn bare_at_waits_for_a_choice_while_folders_distinguish_use_from_open() {
    let root = tempfile::tempdir().unwrap();
    let mut app = at_app(root.path());
    type_text(&mut app, "@");
    listed(&mut app);
    let rendered = screen(&mut app, 120, 30);
    assert!(rendered.contains("↑/↓ choose"), "{rendered}");
    app.key(code(CrosstermKeyCode::Enter));
    assert_eq!(app.editor.text(), "@", "no guess on a bare @");
    assert!(app.pending.is_none());

    // This fixture's stable shallow-first order keeps .gitignore, docs/, src/.
    let docs = match app.at_matches() {
        Some((_, AtState::Ready(page))) => page
            .rows
            .iter()
            .position(|entry| entry.path == "docs/")
            .expect("docs folder in the bare listing"),
        _ => panic!("expected a ready path page"),
    };
    for _ in 0..docs {
        app.key(code(CrosstermKeyCode::Down));
        screen(&mut app, 120, 30);
    }
    screen(&mut app, 120, 30);
    app.key(code(CrosstermKeyCode::Tab));
    assert_eq!(app.editor.text(), "@docs/", "Tab opens a folder in place");
    listed(&mut app);
    let rendered = screen(&mut app, 120, 30);
    assert!(rendered.contains("This folder"), "{rendered}");
    assert!(rendered.contains("docs/my notes.md"), "{rendered}");
    assert!(!rendered.contains("src/"), "{rendered}");

    // From the self row, Tab highlights its first child without inserting.
    app.key(code(CrosstermKeyCode::Tab));
    assert_eq!(app.editor.text(), "@docs/");
    let rendered = screen(&mut app, 120, 30);
    assert!(rendered.contains("docs/my notes.md"), "{rendered}");
    app.key(code(CrosstermKeyCode::Enter));
    assert_eq!(app.editor.text(), "@\"docs/my notes.md\" ");
    assert!(app.pending.is_none());

    // Enter uses the selected folder, including an empty explicit directory.
    let mut app = at_app(root.path());
    app.editor.set_text("@empty/");
    app.editor_revision += 1;
    listed(&mut app);
    let rendered = screen(&mut app, 120, 30);
    assert!(rendered.contains("This folder"), "{rendered}");
    assert!(rendered.contains("No visible children"), "{rendered}");
    app.key(code(CrosstermKeyCode::Tab));
    assert_eq!(app.editor.text(), "@empty/");
    assert!(!app.path_tab_waiting());
    screen(&mut app, 120, 30);
    app.key(code(CrosstermKeyCode::Enter));
    assert_eq!(app.editor.text(), "@empty/ ");
    assert!(app.pending.is_none());

    // A directory under the cwd is searched recursively, inserted cwd-relative.
    let mut app = at_app(root.path());
    app.editor.set_text("@src/deepn");
    app.editor_revision += 1;
    listed(&mut app);
    let rendered = screen(&mut app, 120, 30);
    assert!(rendered.contains("src/a/b/deepname.rs"), "{rendered}");
    assert!(!rendered.contains("src/main.rs"), "{rendered}");
    app.key(code(CrosstermKeyCode::Tab));
    assert_eq!(app.editor.text(), "@src/a/b/deepname.rs ");

    let mut app = at_app(root.path());
    app.editor.set_text("@~");
    app.editor_revision += 1;
    listed(&mut app);
    screen(&mut app, 120, 30);
    app.key(code(CrosstermKeyCode::Tab));
    assert_eq!(
        app.editor.text(),
        "@~",
        "self Tab selects rather than inserts"
    );
    screen(&mut app, 120, 30);
    app.key(code(CrosstermKeyCode::Tab));
    assert_eq!(app.editor.text(), "@~/notes/");
    listed(&mut app);
    let rendered = screen(&mut app, 120, 30);
    assert!(rendered.contains("~/notes/todo.md"), "{rendered}");
    app.key(code(CrosstermKeyCode::Enter));
    assert_eq!(app.editor.text(), "@~/notes/ ");

    let mut app = at_app(root.path());
    app.editor.set_text("@../ho");
    app.editor_revision += 1;
    listed(&mut app);
    screen(&mut app, 120, 30);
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
    assert_eq!(app.editor.mode(), Mode::Insert);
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
    assert_eq!(app.editor.mode(), Mode::Normal);
    assert!(app.at_query().is_none(), "normal mode");

    // Before the search arrives, Enter still cannot send an active reference.
    let mut app = at_app(root.path());
    type_text(&mut app, "@x");
    app.key(code(CrosstermKeyCode::Enter));
    assert!(app.pending.is_none());
    assert_eq!(app.editor.text(), "@x");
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
    screen(&mut app, 120, 30);
    app.key(code(CrosstermKeyCode::Tab));
    assert_eq!(app.editor.text(), "@\"my dir/\"");
    assert_eq!(app.editor.cursor_offset(), 9, "before the closing quote");
    listed(&mut app);
    type_text(&mut app, "inn");
    assert_eq!(app.editor.text(), "@\"my dir/inn\"");
    listed(&mut app);
    screen(&mut app, 120, 30);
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
    let Some(Work::Send(Submission { text, .. })) = app.pending.take() else {
        panic!("enter resends the recalled message");
    };
    assert_eq!(text, "look at @src");
}

#[test]
fn path_wait_is_draft_bound_and_keeps_an_unrelated_notice() {
    let root = tempfile::tempdir().unwrap();
    let mut app = at_app(root.path());
    type_text(&mut app, "@");
    app.notice(message::Severity::Info, "Unrelated notice");
    app.key(code(CrosstermKeyCode::Tab));
    assert!(app.path_tab_waiting());
    app.selected = Some("agent-b".into());
    assert!(!app.path_tab_waiting());
    app.selected = Some("agent-a".into());
    type_text(&mut app, "m");
    assert!(!app.path_tab_waiting());
    assert_eq!(app.notice_text(), "Unrelated notice");
    assert_eq!(app.editor.text(), "@m");
    assert_eq!(app.editor.cursor_offset(), 2);

    app.editor.set_text("@");
    app.editor_revision += 1;
    listed(&mut app);
    screen(&mut app, 120, 30);
    app.key(code(CrosstermKeyCode::Enter));
    assert!(app.pending.is_none() && !app.popup.slash_chosen);
    assert_eq!(app.editor.text(), "@", "bare @ never guesses or sends");
    app.key(code(CrosstermKeyCode::Down));
    assert_eq!(app.notice_text(), "Unrelated notice");
    assert!(app.popup.slash_chosen);
    assert_eq!(app.popup.slash_index, 1);
    screen(&mut app, 120, 30);
    app.key(code(CrosstermKeyCode::Tab));
    assert_eq!(app.editor.text(), "@docs/");
    assert_eq!(app.editor.cursor_offset(), 6);
    assert!(app.pending.is_none());
}

#[test]
fn path_completion_mid_text_keeps_one_space() {
    let root = tempfile::tempdir().unwrap();
    let mut app = at_app(root.path());
    app.editor.set_text("@ma rest");
    app.editor.replace(0, 3, "@ma", 3);
    app.editor_revision += 1;
    listed(&mut app);
    screen(&mut app, 120, 30);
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
        transcript: TranscriptState {
            kitty,
            view: TranscriptView::new(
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
    app.transcript.previous_max = usize::MAX;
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
    app.transcript.view.scroll = 3;
    assert!(draw_images(&mut app, &mut terminal).is_empty());
    assert_eq!(placeholder_cells(&terminal).len(), 30);

    // Scrolled past: no placeholder cells remain, and nothing is deleted
    // (the layout still has it, so scrolling back needs no resend).
    app.transcript.view.scroll = 6;
    assert!(draw_images(&mut app, &mut terminal).is_empty());
    assert!(placeholder_cells(&terminal).is_empty());

    // A narrow pane re-fits the image: the new size is sent, the old deleted.
    app.transcript.view.scroll = 0;
    app.focus = Focus::Transcript;
    let mut narrow = Terminal::new(TestBackend::new(9, 30)).unwrap();
    let resent = String::from_utf8(draw_images(&mut app, &mut narrow)).unwrap();
    assert!(
        resent.starts_with(&format!("\x1b_Ga=d,d=I,i={id},q=2\x1b\\")),
        "{resent:?}"
    );
    assert!(resent.contains("\x1b_Ga=T,U=1,f=100,"));

    // After an attach or $EDITOR the screen was re-entered: sent again.
    app.transcript.images.forget();
    let again = String::from_utf8(draw_images(&mut app, &mut narrow)).unwrap();
    assert!(again.starts_with("\x1b_Ga=d,d=I,i="), "{again:?}");
    assert!(again.contains("\x1b_Ga=T,U=1,"), "{again:?}");
}

#[test]
fn without_confirmed_graphics_images_are_text_and_no_escapes_are_written() {
    let mut app = image_app(None);
    app.transcript.previous_max = usize::MAX;
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    assert!(draw_images(&mut app, &mut terminal).is_empty());
    assert!(placeholder_cells(&terminal).is_empty());
    let text = screen(&mut app, 100, 30);
    assert!(text.contains("[image: image/png 100×100]"), "{text}");
}

fn stopped(id: &str) -> AgentRow {
    let mut agent = row(id);
    agent.lifecycle = Lifecycle::Stopped(StopReason::User);
    agent
}

#[test]
fn modal_repository_choices_and_remove_results_accept_wheel_but_never_confirm() {
    let mut app = app();
    app.open_director_create();
    let dialog = app.director_create.as_mut().unwrap();
    dialog.name = "peer name".into();
    dialog.repo_focused = true;
    dialog.repos = Some(Ok((0..24)
        .map(|i| demi_protocol::daemon::DirectorRepo {
            key: format!("repo-{i:02}"),
            repo_root: format!("/repo-{i:02}"),
            workspace_path: None,
        })
        .collect()));
    screen(&mut app, 36, 15);
    let repos = app.hit_rects.director_repos;
    app.mouse(MouseEventKind::ScrollDown, repos.x + 1, repos.y - 1);
    assert_eq!(app.director_create.as_ref().unwrap().repo_cursor, 0);
    app.mouse(MouseEventKind::ScrollDown, repos.x + 1, repos.y);
    let dialog = app.director_create.as_ref().unwrap();
    assert_eq!(dialog.repo_cursor, 1);
    assert_eq!(dialog.name, "peer name");
    assert!(dialog.checked.is_empty() && app.pending.is_none());
    app.key(code(CrosstermKeyCode::Esc));
    assert!(app.director_create.is_none());

    app.removed(
        &"agent-a".into(),
        RemoveChoice::Keep,
        Err(OperationError::Refused("long explanation ".repeat(60))),
    );
    let initial = screen(&mut app, 36, 15);
    let area = app.hit_rects.remove_result;
    app.mouse(MouseEventKind::ScrollDown, area.x + 1, area.y + 2);
    let after = screen(&mut app, 36, 15);
    assert!(initial.contains("was not deleted") && !after.contains("was not deleted"));
    app.mouse(MouseEventKind::ScrollUp, area.x + 1, area.y + 2);
    assert!(screen(&mut app, 36, 15).contains("was not deleted"));
    app.key(code(CrosstermKeyCode::Esc));
    assert!(app.remove.is_none() && app.pending.is_none());
}

#[test]
fn space_a_d_refuses_the_known_primary_live_agents_and_parents_without_a_dialog() {
    let mut director = row("boss");
    director.role = Role::Director;
    let mut parent = stopped("parent");
    parent.workspace_id = Some("ws".into());
    let child = tree_agent("child", "child", Some("parent"));
    for (selected, expected) in [
        ("boss", "primary director"),
        ("agent-a", "running. Stop this agent first."),
        ("parent", "still has children"),
    ] {
        let mut app = app();
        app.agents
            .extend([director.clone(), parent.clone(), child.clone()]);
        app.primary_director_id = Some("boss".into());
        app.selected = Some(selected.into());
        app.key(key(' '));
        app.key(key('a'));
        app.key(key('d'));
        assert!(app.remove.is_none(), "{selected}: no dialog");
        assert!(
            app.notice_text().contains(expected),
            "{selected}: {}",
            app.notice_text()
        );
        assert!(app.pending.is_none());
    }
}

#[test]
fn space_a_d_allows_a_stopped_leaf_peer_director_to_use_normal_deletion() {
    let mut primary = row("primary");
    primary.role = Role::Director;
    let mut peer = stopped("peer");
    peer.role = Role::Director;
    let mut app = app();
    app.agents.extend([primary, peer]);
    app.primary_director_id = Some("primary".into());
    app.selected = Some("peer".into());

    app.key(key(' '));
    app.key(key('a'));
    app.key(key('d'));
    assert!(app.remove.is_some());
    assert!(screen(&mut app, 100, 30).contains("peer · stopped"));
    app.key(key('k'));
    assert!(matches!(
        app.pending,
        Some(Work::Remove { ref id, choice: RemoveChoice::Keep }) if id == &AgentId::from("peer")
    ));
}

#[test]
fn removal_dialog_offers_only_allowed_workspace_choices_and_says_why() {
    let mut isolated = stopped("solo");
    isolated.workspace_id = Some("ws-solo".into());
    isolated.workspace_creator = Some("solo".into());
    isolated.jj_workspace = Some("demi-solo".into());
    let mut fork = stopped("fork");
    fork.workspace_id = Some("ws-fork".into());
    fork.jj_workspace = Some("demi-fork".into());
    fork.workspace_creator = Some("fork".into());
    fork.workspace_project_lead = Some("solo".into());
    let mut joined = stopped("joined");
    joined.workspace_id = Some("ws-shared".into());
    joined.workspace_creator = Some("joined".into());
    joined.jj_workspace = Some("demi-joined".into());
    let mut lone_joiner = stopped("lone-joiner");
    lone_joiner.workspace_id = Some("ws-other".into());
    lone_joiner.jj_workspace = Some("demi-other".into());
    lone_joiner.workspace_creator = Some("creator".into());
    let mut sibling = row("sibling");
    sibling.workspace_id = Some("ws-shared".into());
    let mut forgotten = stopped("forgotten");
    forgotten.workspace_id = Some("ws-gone".into());
    forgotten.workspace_creator = Some("forgotten".into());
    let shared = stopped("shared");
    for (selected, available, reason) in [
        ("solo", "kfD", None),
        ("fork", "D", Some("fold this descendant")),
        ("joined", "k", Some("other agents use this workspace")),
        (
            "lone-joiner",
            "k",
            Some("not the recorded workspace creator"),
        ),
        ("forgotten", "kD", Some("no live JJ registration")),
        ("shared", "k", Some("No Demi workspace. Files stay.")),
    ] {
        let mut app = app();
        app.agents.extend([
            isolated.clone(),
            fork.clone(),
            joined.clone(),
            lone_joiner.clone(),
            sibling.clone(),
            forgotten.clone(),
            shared.clone(),
        ]);
        app.selected = Some(selected.into());
        app.key(key(' '));
        app.key(key('a'));
        app.key(key('d'));
        let text = screen(&mut app, 100, 30);
        assert!(
            text.contains(&format!("{selected} · stopped")),
            "{selected}: {text}"
        );
        if let Some(reason) = reason {
            assert!(text.contains(reason), "{selected}: {text}");
        }
        for choice in ['k', 'f', 'D'] {
            if available.contains(choice) {
                continue;
            }
            app.key(key(choice));
            assert!(app.pending.is_none(), "{selected}: {choice} must not run");
        }
        // Keys never reach the tree behind the dialog.
        app.key(key('j'));
        assert_eq!(app.selected.as_ref().unwrap().0, selected);
        app.key(code(CrosstermKeyCode::Esc));
        assert!(app.remove.is_none());
        assert!(app.pending.is_none());
    }
}

#[test]
fn removal_choice_queues_one_call_and_the_result_shows_the_workspace_outcome() {
    use crate::app::remove::RemoveChoice;
    use demi_protocol::history::{RemoveResult, RemoveWorkspace};
    let mut solo = stopped("solo");
    solo.workspace_id = Some("ws-solo".into());
    solo.workspace_creator = Some("solo".into());
    solo.jj_workspace = Some("demi-solo".into());
    let mut app = app();
    app.agents.push(solo);
    app.selected = Some("solo".into());
    app.key(key(' '));
    app.key(key('a'));
    app.key(key('d'));
    app.key(key('f'));
    assert!(app.pending.is_none(), "unpainted review cannot apply");
    screen(&mut app, 54, 28);
    for event in [
        repeat(CrosstermKeyCode::Enter),
        KeyEvent {
            kind: KeyEventKind::Release,
            ..key('D')
        },
        KeyEvent::new(CrosstermKeyCode::Enter, KeyModifiers::ALT),
        ctrl('f'),
        KeyEvent::new(
            CrosstermKeyCode::Char('D'),
            KeyModifiers::SHIFT | KeyModifiers::ALT,
        ),
    ] {
        app.key(event);
        assert!(app.remove.is_some() && app.pending.is_none(), "{event:?}");
    }
    app.key(key('f'));
    let Some(Work::Remove { choice, .. }) = &app.pending else {
        panic!("f queues a removal");
    };
    assert_eq!(choice.workspace(), RemoveWorkspace::ForgetKeepDir);
    assert!(app.mutation_pending());
    app.key(key('k'));
    assert!(
        matches!(&app.pending, Some(Work::Remove { choice, .. }) if *choice == RemoveChoice::Forget),
        "a second choice is not queued"
    );
    let result = |forgotten| RemoveResult {
        workspace_id: Some("ws-solo".into()),
        workspace_path: Some("/ws/solo".into()),
        jj_workspace: Some("demi-solo".into()),
        workspace_forgotten: forgotten,
    };

    app.pending.take();
    app.removed(&"solo".into(), RemoveChoice::Forget, Ok(result(true)));
    assert!(!app.mutation_pending());
    let text = screen(&mut app, 120, 30);
    assert!(text.contains("Deleted solo."), "{text}");
    assert!(text.contains("files kept at /ws/solo"), "{text}");
    app.key(code(CrosstermKeyCode::Esc));
    assert!(app.remove.is_none(), "Esc closes the result");

    // A failed cache step can be partial, so it is a Check.
    app.removed(
        &"solo".into(),
        RemoveChoice::Delete,
        Err(OperationError::Unconfirmed("workspace forgotten and its directory deleted, but cache directory not deleted: busy; agent kept".into())),
    );
    let text = screen(&mut app, 120, 30);
    assert!(
        text.contains("Delete solo not confirmed: workspace forgotten"),
        "{text}"
    );
    assert!(text.contains("cache directory not deleted: busy"), "{text}");
    assert!(
        !app.notice_text().contains("Delete solo refused"),
        "no duplicate Notice"
    );
    app.key(code(CrosstermKeyCode::Esc));

    // Keep never claims a workspace mutation.
    app.removed(&"solo".into(), RemoveChoice::Keep, Ok(result(false)));
    let text = screen(&mut app, 120, 30);
    assert!(text.contains("Workspace kept at /ws/solo"), "{text}");
}

#[test]
fn removal_choices_stay_visible_on_a_short_narrow_screen() {
    let mut solo = stopped("solo");
    solo.workspace_id = Some("ws-solo".into());
    solo.workspace_creator = Some("solo".into());
    solo.jj_workspace = Some("demi-solo".into());
    let mut app = app();
    app.agents.push(solo);
    app.selected = Some("solo".into());
    app.key(key(' '));
    app.key(key('a'));
    app.key(key('d'));
    let text = screen(&mut app, 40, 22);
    for label in [
        "Keep workspace",
        "Forget workspace; keep files",
        "Review file deletion",
    ] {
        assert!(text.contains(label), "{label}: {text}");
    }
}

#[test]
fn removing_a_selected_chat_falls_back_to_its_director_then_a_snapshot_row() {
    let mut director = row("director");
    director.role = Role::Director;
    let mut child = row("child");
    child.parent_id = Some("director".into());
    let mut app = App {
        agents: vec![row("fallback"), director, child],
        selected: Some("child".into()),
        ..App::default()
    };

    app.notify(Notification::RowRemoved(demi_protocol::daemon::IdParams {
        id: "child".into(),
    }));
    assert_eq!(app.selected.as_ref().unwrap().0, "director");

    app.notify(Notification::RowRemoved(demi_protocol::daemon::IdParams {
        id: "director".into(),
    }));
    assert_eq!(app.selected.as_ref().unwrap().0, "fallback");
}
