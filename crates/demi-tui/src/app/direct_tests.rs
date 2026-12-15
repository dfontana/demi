use super::*;
use crate::app::{Link, LinkState, SendMode, Snapshot, test_support::row};
use demi_protocol::{agent::AgentRow, interaction::InteractionRequest};
use ratatui::{Terminal, backend::TestBackend};
use serde_json::json;

fn id(name: &str) -> AgentId {
    AgentId::from(name)
}

fn authority(handler: ProjectHandler, revision: u64) -> ProjectAuthority {
    ProjectAuthority {
        lead_id: id("lead"),
        director_id: id("director"),
        handler,
        revision,
    }
}

fn rows(handler: ProjectHandler, revision: u64) -> Vec<AgentRow> {
    let mut director = row("director");
    director.role = Role::Director;
    let mut lead = row("lead");
    lead.parent_id = Some(director.id.clone());
    lead.project_authority = Some(authority(handler, revision));
    let mut worker = row("worker");
    worker.parent_id = Some(lead.id.clone());
    worker.project_authority = lead.project_authority.clone();
    let mut other = row("other");
    other.parent_id = Some(director.id.clone());
    other.project_authority = Some(ProjectAuthority {
        lead_id: other.id.clone(),
        director_id: director.id.clone(),
        revision: 0,
        handler: ProjectHandler::Owner,
    });
    vec![director, lead, worker, other]
}

fn app(handler: ProjectHandler) -> App {
    App {
        agents: rows(handler, 7),
        selected: Some(id("lead")),
        link: LinkState {
            state: Link::Up,
            connected: true,
            ..LinkState::default()
        },
        direct: DirectWork {
            supported: true,
            fresh: true,
            ..DirectWork::default()
        },
        ..App::default()
    }
}

fn enter() -> KeyEvent {
    KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)
}

fn paint(app: &mut App, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|frame| app.draw_direct(frame, frame.area()))
        .unwrap();
    let buffer = terminal.backend().buffer();
    buffer.content().iter().map(|cell| cell.symbol()).collect()
}

fn paint_app(app: &mut App, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| app.draw(frame)).unwrap();
    terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|cell| cell.symbol())
        .collect()
}

fn press(app: &mut App, keys: &str) {
    for ch in keys.chars() {
        app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
}

fn status_read(app: &mut App, label: &str, exact: Option<&str>) -> ReadAuthority {
    press(app, " p");
    for (w, h) in [(40, 22), (54, 28), (80, 24), (120, 24)] {
        let display = paint_app(app, w, h);
        assert!(display.contains("Space p · Project"), "{w}×{h}: {display}");
        assert!(
            display.contains(&format!("c  {label}")),
            "{w}×{h}: {display}"
        );
    }
    press(app, "c");
    let Some(Work::ProjectAuthority(query)) = app.take_direct_read() else {
        panic!("expected read for {label}")
    };
    assert_eq!(query.params.lead_id, id("lead"));
    assert_eq!(query.params.operation_id.as_deref(), exact);
    query
}

fn stage_note(app: &mut App, text: &str) {
    preview(app, Intent::Handback, vec![], None);
    app.handle_direct_key(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::NONE));
    app.direct_paste(text);
    app.handle_direct_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
    assert!(app.pending.is_none());
}

fn submit_handback(app: &mut App) -> String {
    paint_app(app, 54, 28);
    app.key(enter());
    let Some(Work::ProjectTransfer {
        operation_id,
        command: TransferCommand::Handback(_),
        ..
    }) = app.pending.take()
    else {
        panic!("expected handback")
    };
    operation_id
}

fn preview(
    app: &mut App,
    intent: Intent,
    requests: Vec<RequestId>,
    outcome: Option<ConfirmedOutcome>,
) {
    app.open_direct(intent);
    let Some(Work::ProjectAuthority(read)) = app.take_direct_read() else {
        panic!("expected read")
    };
    assert_eq!(read.params.lead_id, id("lead"));
    let authority = app.project_authority_for(&id("lead"));
    app.direct_read_completed(
        read,
        Ok(ProjectAuthorityResult {
            authority,
            pending_requests: requests,
            confirmed_outcome: outcome,
            receipt: None,
        }),
    );
}

fn take(app: &mut App) -> String {
    preview(app, Intent::Take, vec![], None);
    paint(app, 54, 28);
    assert!(app.handle_direct_key(enter()));
    let Some(Work::ProjectTransfer {
        lead,
        operation_id,
        command: TransferCommand::Take(params),
    }) = app.pending.take()
    else {
        panic!("expected take")
    };
    assert_eq!(lead, id("lead"));
    assert_eq!(params.expected_revision, 7);
    assert_eq!(params.operation_id, operation_id);
    operation_id
}

#[test]
fn viewing_delegated_lead_blocks_send_and_never_takes_over() {
    let mut app = app(ProjectHandler::Director);
    assert_eq!(
        app.direct_handler_label(&id("worker")),
        Some("Director handling")
    );
    assert!(app.can_work_directly());
    assert!(!app.can_hand_back());
    assert!(app.direct_composer_hint().unwrap().contains("View only"));
    app.editor.set_text("my draft");
    app.submit_input(Submission::new(
        id("lead"),
        "my draft".into(),
        SendMode::FollowUp,
        0,
    ));
    assert!(app.pending.is_none());
    assert_eq!(app.editor.text(), "my draft");
    assert_eq!(
        app.direct_handler_label(&id("lead")),
        Some("Director handling")
    );
    assert!(app.direct_leader_scope().unwrap().0.contains(":7:"));
}

#[test]
fn take_needs_visible_confirmation_and_rejects_stale_preview_after_restart() {
    let mut app = app(ProjectHandler::Director);
    preview(&mut app, Intent::Take, vec![RequestId::from("one")], None);
    assert!(app.handle_direct_key(enter()));
    assert!(app.pending.is_none());
    for (w, h) in [(40, 22), (40, 40), (54, 28), (80, 24), (120, 24)] {
        let painted = paint(&mut app, w, h);
        assert!(painted.contains("Take lead?"), "{w}×{h}: {painted}");
        assert!(painted.contains("Enter take"), "{w}×{h}: {painted}");
    }
    app.direct_disconnected();
    app.direct_snapshot(true);
    paint(&mut app, 54, 28);
    assert!(app.handle_direct_key(enter()));
    assert!(app.pending.is_none());
    assert!(paint(&mut app, 54, 28).contains("Stale preview"));
}

#[test]
fn uncertain_transfer_isolated_to_one_branch_and_reconciles_only_exact_receipt() {
    let mut app = app(ProjectHandler::Director);
    let operation = take(&mut app);
    assert!(app.direct_transfer_dispatchable(&id("lead"), &operation));
    assert!(app.direct_send_fence(&id("worker")).is_none());
    assert!(app.direct_ready_authority(&id("other")).is_some());
    app.direct_transfer_completed(
        id("lead"),
        operation.clone(),
        Err(OperationError::Unconfirmed("lost".into())),
    );
    app.agents = rows(ProjectHandler::Owner, 8); // current row alone is not an operation receipt
    assert_eq!(
        app.direct_handler_label(&id("lead")),
        Some("Check transfer")
    );
    app.open_direct_details();
    let Some(Work::ProjectAuthority(query)) = app.take_direct_read() else {
        panic!("expected status read")
    };
    assert_eq!(
        query.params.operation_id.as_deref(),
        Some(operation.as_str())
    );
    let current = authority(ProjectHandler::Owner, 8);
    let mut status = ProjectAuthorityResult {
        authority: Some(current.clone()),
        receipt: None,
        pending_requests: Vec::new(),
        confirmed_outcome: None,
    };
    app.direct_read_completed(query, Ok(status.clone()));
    assert!(app.pending.is_none()); // never replay
    assert_eq!(
        app.direct_handler_label(&id("lead")),
        Some("Check transfer")
    );
    app.selected = Some(id("worker"));
    let applied = TransferReceipt {
        operation_id: operation.clone(),
        authority: current,
        disposition: TransferDisposition::Applied,
        note_status: None,
    };
    for wrong in [
        TransferReceipt {
            operation_id: "another-op".into(),
            ..applied.clone()
        },
        TransferReceipt {
            authority: ProjectAuthority {
                lead_id: id("other"),
                ..applied.authority.clone()
            },
            ..applied.clone()
        },
        TransferReceipt {
            authority: ProjectAuthority {
                revision: 9,
                ..applied.authority.clone()
            },
            ..applied.clone()
        },
    ] {
        app.open_direct_details();
        let Some(Work::ProjectAuthority(query)) = app.take_direct_read() else {
            panic!("expected status read")
        };
        status.receipt = Some(wrong);
        app.direct_read_completed(query, Ok(status.clone()));
        assert!(paint(&mut app, 54, 28).contains("Outcome unknown"));
        assert!(app.direct_ready_authority(&id("lead")).is_none());
        assert!(app.pending.is_none());
    }
    app.open_direct_details();
    let Some(Work::ProjectAuthority(query)) = app.take_direct_read() else {
        panic!("expected status read")
    };
    status.receipt = Some(applied);
    app.direct_read_completed(query, Ok(status));
    assert_eq!(
        app.direct_handler_label(&id("worker")),
        Some("You handling")
    );
    assert_eq!(app.selected, Some(id("worker")));
    assert!(paint(&mut app, 54, 28).contains("Recorded operation"));
    app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    app.selected = Some(id("worker"));
    app.direct_paint_composer(&id("worker"));
    assert_eq!(
        app.direct_send_fence(&id("worker")),
        Some(Some(fence(&authority(ProjectHandler::Owner, 8))))
    );
}

#[test]
fn queued_return_is_not_acknowledged_and_blocks_stale_owner_send() {
    let mut app = app(ProjectHandler::Owner);
    let decision = ConfirmedOutcome {
        request_id: RequestId::from("decision-1"),
        agent_id: id("lead"),
        text: "Owner confirmed this".into(),
    };
    preview(&mut app, Intent::Handback, vec![], Some(decision.clone()));
    let preview = paint(&mut app, 54, 28);
    assert!(preview.contains("decision-1"));
    app.handle_direct_key(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::NONE));
    app.direct_paste("Continue this, not the chat draft");
    app.handle_direct_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
    assert!(app.pending.is_none());
    paint(&mut app, 54, 28);
    app.handle_direct_key(enter());
    let Some(Work::ProjectTransfer {
        operation_id,
        command: TransferCommand::Handback(params),
        ..
    }) = app.pending.take()
    else {
        panic!("expected handback")
    };
    assert_eq!(params.expected_outcome_id, Some(decision.request_id));
    assert_eq!(params.note, "Continue this, not the chat draft");
    let current = authority(ProjectHandler::Director, 8);
    let mut receipt = TransferReceipt {
        operation_id: operation_id.clone(),
        authority: current.clone(),
        disposition: TransferDisposition::Applied,
        note_status: Some(ReturnNoteStatus::Queued),
    };
    app.direct_transfer_completed(id("lead"), operation_id.clone(), Ok(receipt.clone()));
    assert_eq!(
        paint(&mut app, 40, 22)
            .matches("Note queued, not acknowledged")
            .count(),
        1
    );
    assert!(app.direct_send_fence(&id("lead")).is_none());
    app.handle_direct_key(enter());
    let Some(Work::ProjectAuthority(query)) = app.take_direct_read() else {
        panic!("expected status read")
    };
    assert_eq!(query.params.operation_id, Some(operation_id));
    receipt.note_status = Some(ReturnNoteStatus::Acknowledged);
    app.direct_read_completed(
        query,
        Ok(ProjectAuthorityResult {
            authority: Some(current),
            receipt: Some(receipt),
            pending_requests: vec![],
            confirmed_outcome: None,
        }),
    );
    assert!(paint(&mut app, 80, 24).contains("Note acknowledged by the director session"));
    assert!(app.pending.is_none());
}

#[test]
fn lost_handback_status_has_independent_proof_after_replacement_or_retake() {
    for replace_director in [false, true] {
        let mut app = app(ProjectHandler::Owner);
        app.selected = Some(id("worker"));
        app.editor_agent = app.selected.clone();
        app.editor.set_text("keep my chat draft");
        stage_note(&mut app, "separate note");
        let operation = submit_handback(&mut app);
        app.direct_transfer_completed(
            id("lead"),
            operation.clone(),
            Err(OperationError::Unconfirmed("lost response".into())),
        );
        app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        let mut current = authority(ProjectHandler::Owner, 9);
        if replace_director {
            current.director_id = id("new-director");
            current.handler = ProjectHandler::Director;
        }
        app.agents = rows(current.handler, 9);
        app.agents[0].id = current.director_id.clone();
        app.agents[1].parent_id = Some(current.director_id.clone());
        for row in &mut app.agents[1..] {
            row.project_authority.as_mut().unwrap().director_id = current.director_id.clone();
        }
        app.agents[3].parent_id = Some(current.director_id.clone());
        let read = status_read(&mut app, "Check transfer", Some(&operation));
        let receipt = TransferReceipt {
            operation_id: operation.clone(),
            authority: authority(ProjectHandler::Director, 8),
            disposition: TransferDisposition::Applied,
            note_status: Some(ReturnNoteStatus::Unconfirmed),
        };
        app.direct_read_completed(
            read,
            Ok(ProjectAuthorityResult {
                authority: Some(current.clone()),
                receipt: Some(receipt.clone()),
                pending_requests: vec![],
                confirmed_outcome: None,
            }),
        );
        assert_eq!(app.direct.observed.get(&id("lead")), Some(&current));
        assert_eq!(
            app.direct_ready_authority(&id("worker")),
            Some(current.clone())
        );
        for (w, h) in [(40, 22), (54, 28), (80, 24), (120, 24)] {
            let display = paint_app(&mut app, w, h);
            assert!(
                display.contains(&format!(
                    "Current on read: {} · revision 9.",
                    handler_name(current.handler)
                )),
                "{w}×{h}: {display}"
            );
            assert!(
                display.contains("Recorded operation:"),
                "{w}×{h}: {display}"
            );
            assert!(
                display.contains("Applied · Director · rev 8"),
                "{w}×{h}: {display}"
            );
            assert!(
                display.contains("Note acknowledgement is unconfirmed."),
                "{w}×{h}: {display}"
            );
            assert!(!display.contains("returned"), "{w}×{h}: {display}");
        }
        app.key(enter()); // Enter can only check the exact receipt again.
        let Some(Work::ProjectAuthority(check)) = app.take_direct_read() else {
            panic!("expected exact re-read")
        };
        assert_eq!(
            check.params.operation_id.as_deref(),
            Some(operation.as_str())
        );
        app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(!app.desk_is_open());
        assert!(!app.direct_has_dialog());
        assert_eq!(app.focus, Focus::Transcript);
        assert_eq!(app.selected, Some(id("worker")));
        assert_eq!(app.editor_agent, app.selected);
        assert_eq!(app.editor.text(), "keep my chat draft");
        assert!(app.pending.is_none());
        status_read(&mut app, "Handler status", Some(&operation));
    }
}

#[test]
fn authority_check_uses_actual_keyboard_path_without_granting_authority() {
    let mut app = app(ProjectHandler::Director);
    app.agents[1].project_authority = None;
    app.selected = Some(id("worker"));
    let query = status_read(&mut app, "Check handler", None);
    app.direct_read_completed(
        query,
        Ok(ProjectAuthorityResult {
            authority: None,
            receipt: None,
            pending_requests: vec![],
            confirmed_outcome: None,
        }),
    );
    assert!(paint_app(&mut app, 40, 22).contains("Current handler not verified"));
    app.key(enter());
    assert!(matches!(
        app.take_direct_read(),
        Some(Work::ProjectAuthority(_))
    ));
    app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(app.pending.is_none());
    assert!(app.direct_send_fence(&id("worker")).is_none());
}

#[test]
fn a_newer_replacement_row_supersedes_a_cached_observation() {
    let mut app = app(ProjectHandler::Director);
    let old = authority(ProjectHandler::Director, 7);
    assert!(app.direct_observe(&old));
    let mut rows = rows(ProjectHandler::Director, 8);
    rows[0].id = id("replacement");
    rows[1].parent_id = Some(id("replacement"));
    for row in &mut rows[1..] {
        row.project_authority.as_mut().unwrap().director_id = id("replacement");
    }
    app.agents = rows;
    let current = app.project_authority_for(&id("worker")).unwrap();
    assert_eq!(
        app.direct_ready_authority(&id("worker")),
        Some(current.clone())
    );
    assert!(app.direct_observe(&current));
    assert!(!app.direct_observe(&old));
    assert_eq!(app.direct_ready_authority(&id("worker")), Some(current));
}

#[test]
fn checking_an_inflight_take_does_not_inherit_the_preview_navigation() {
    let mut app = app(ProjectHandler::Director);
    app.selected = Some(id("worker"));
    let operation = take(&mut app);
    app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    press(&mut app, " pc");
    assert!(paint_app(&mut app, 40, 22).contains("Switching…"));
    app.direct_transfer_completed(
        id("lead"),
        operation.clone(),
        Ok(TransferReceipt {
            operation_id: operation,
            authority: authority(ProjectHandler::Owner, 8),
            disposition: TransferDisposition::Applied,
            note_status: None,
        }),
    );
    assert!(paint_app(&mut app, 40, 22).contains("Recorded operation:"));
    assert_eq!(app.selected, Some(id("worker")));
    assert!(app.pending.is_none());
}

#[test]
fn newer_push_makes_an_open_return_confirmation_historical() {
    let mut app = app(ProjectHandler::Owner);
    app.selected = Some(id("worker"));
    stage_note(&mut app, "separate note");
    let operation = submit_handback(&mut app);
    app.direct_transfer_completed(
        id("lead"),
        operation.clone(),
        Ok(TransferReceipt {
            operation_id: operation,
            authority: authority(ProjectHandler::Director, 8),
            disposition: TransferDisposition::Applied,
            note_status: Some(ReturnNoteStatus::Acknowledged),
        }),
    );
    assert!(paint_app(&mut app, 54, 28).contains("Return confirmed."));
    app.agents = rows(ProjectHandler::Owner, 9);
    let display = paint_app(&mut app, 40, 22);
    assert!(display.contains("Return recorded.") && !display.contains("Esc Desk"));
    app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(!app.desk_is_open());
    assert_eq!(app.selected, Some(id("worker")));
    assert!(app.pending.is_none());
}

#[test]
fn quit_counts_staged_notes_and_exact_transfer_even_after_dispatch_progress_ends() {
    use crossterm::event::MouseButton;
    let mut app = app(ProjectHandler::Owner);
    app.agents[1].name = "long-recipient-名".repeat(16);
    app.editor_agent = app.selected.clone();
    app.editor.set_text("secret chat draft");
    stage_note(&mut app, "secret staged handback note");
    app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    press(&mut app, " q");
    let display = paint_app(&mut app, 40, 22);
    assert!(
        display.contains("Handback note drafts lost: 1."),
        "{display}"
    );
    assert!(!display.contains("secret staged handback note"));
    app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    preview(&mut app, Intent::Handback, vec![], None);
    paint_app(&mut app, 54, 28);
    app.key(enter());
    app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    press(&mut app, " q");
    let display = paint_app(&mut app, 40, 22);
    assert!(
        display.contains("Unsent transfers dropped: 1."),
        "{display}"
    );
    let Some(Work::ProjectTransfer { operation_id, .. }) = app.pending.take() else {
        panic!("expected pending transfer")
    };
    app.clear_mutation_progress();
    press(&mut app, "q");
    assert!(
        !app.quit,
        "dispatch transition invalidates the painted quit review"
    );
    for (w, h) in [(40, 22), (54, 28), (80, 24), (120, 24)] {
        let display = paint_app(&mut app, w, h);
        assert!(
            display.contains("Transfers: 1 pending, 0 unconfirmed."),
            "{w}×{h}: {display}"
        );
        assert!(display.contains("Local check IDs lost; no cancellation."));
        assert!(display.contains("q quit TUI"));
        assert!(!display.contains("secret staged handback note"));
    }
    app.direct_transfer_completed(
        id("lead"),
        operation_id,
        Err(OperationError::Unconfirmed("lost".into())),
    );
    press(&mut app, "q");
    assert!(
        !app.quit,
        "uncertain operation must be reviewed in the new state"
    );
    let display = paint_app(&mut app, 40, 22);
    assert!(display.contains("Transfers: 0 pending, 1 unconfirmed."));
    let button = app.quit_confirmation.as_ref().unwrap().accept;
    app.key(KeyEvent::new_with_kind(
        KeyCode::Char('q'),
        KeyModifiers::NONE,
        KeyEventKind::Repeat,
    ));
    app.key(enter());
    app.mouse(MouseEventKind::Down(MouseButton::Left), button.x, button.y);
    app.mouse(MouseEventKind::Up(MouseButton::Left), button.x, button.y);
    assert!(!app.quit, "only a deliberate q can quit");
    press(&mut app, "q");
    assert!(app.quit);
    assert_eq!(app.editor.text(), "secret chat draft");
    assert!(app.pending.is_none());
}

fn request(id: &str, agent: &str) -> InteractionRequest {
    serde_json::from_value(json!({
        "id": id, "agentId": agent, "createdAt": 0, "nativeId": id,
        "body": {"kind": "elicitation", "request": {"mode":"form", "sessionId":"s", "message":"Please decide", "requestedSchema": {"type":"object", "properties": {"answer":{"type":"string"}}}}}
    })).unwrap()
}

#[test]
fn exact_open_request_blocks_handback_and_a_repaint_cannot_move_answer_authority() {
    let mut app = app(ProjectHandler::Owner);
    let unrelated = request("two", "other");
    let request = request("one", "worker");
    app.inbox.requests = vec![unrelated, request.clone()];
    preview(&mut app, Intent::Handback, vec![request.id.clone()], None);
    assert!(paint(&mut app, 54, 28).contains("Return paused"));
    assert!(app.handle_direct_key(enter()));
    assert_eq!(app.focus, Focus::Inbox);
    assert_eq!(app.inbox.request, Some(request.id.clone()));
    assert!(app.pending.is_none());
    app.direct_paint_form();
    assert!(
        app.direct_answer_fence(&request.agent_id, &request.id)
            .unwrap()
            .is_some()
    );
    app.agents = rows(ProjectHandler::Director, 8);
    app.direct_paint_form();
    assert!(
        app.direct_answer_fence(&request.agent_id, &request.id)
            .is_none()
    );
    app.direct_reset_form();
    app.direct_paint_form();
    let delegated = app
        .direct_answer_fence(&request.agent_id, &request.id)
        .unwrap()
        .unwrap();
    assert_eq!(delegated.revision, 8); // answer once without taking over
}

#[test]
fn send_authority_must_match_the_painted_recipient_and_revision() {
    let mut app = app(ProjectHandler::Owner);
    app.direct_paint_composer(&id("lead"));
    app.agents = rows(ProjectHandler::Owner, 9);
    app.submit_input(Submission::new(
        id("lead"),
        "keep me".into(),
        SendMode::Auto,
        0,
    ));
    assert!(app.pending.is_none());
    app.direct_paint_composer(&id("lead"));
    app.submit_input(Submission::new(
        id("lead"),
        "keep me".into(),
        SendMode::Auto,
        0,
    ));
    let Some(Work::Send(submission)) = app.pending.take() else {
        panic!("expected fenced send")
    };
    assert_eq!(
        submission.authority,
        Some(fence(&authority(ProjectHandler::Owner, 9)))
    );
    app.agents = rows(ProjectHandler::Owner, 11);
    assert!(!app.direct_valid_send_fence(&submission));
}

#[test]
fn long_handback_requires_painting_all_lines_without_losing_exact_note() {
    let mut app = app(ProjectHandler::Owner);
    let note = "first instruction\n\nlast instruction\n".to_owned();
    app.direct.return_notes.insert(
        id("lead"),
        (authority(ProjectHandler::Owner, 7), note.clone()),
    );
    let outcome = ConfirmedOutcome {
        request_id: RequestId::from("approved-3"),
        agent_id: id("lead"),
        text: (0..35).map(|n| format!("Decision line {n}\n")).collect(),
    };
    preview(&mut app, Intent::Handback, vec![], Some(outcome));
    assert!(paint(&mut app, 40, 22).contains("Scroll to review"));
    app.handle_direct_key(enter());
    assert!(app.pending.is_none());
    for _ in 0..10 {
        app.handle_direct_key(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE));
        paint(&mut app, 40, 22);
    }
    let last = paint(&mut app, 40, 22);
    assert!(last.contains("last instruction"));
    assert!(last.contains("Enter return"));
    app.handle_direct_key(enter());
    let Some(Work::ProjectTransfer {
        command: TransferCommand::Handback(params),
        ..
    }) = app.pending.take()
    else {
        panic!("expected confirmed preview")
    };
    assert_eq!(params.note, note);
}

#[test]
fn missing_descendant_proof_and_downgrade_cannot_grant_a_send() {
    let mut app = app(ProjectHandler::Owner);
    app.agents[2].project_authority = None;
    assert!(app.direct_send_fence(&id("worker")).is_none());
    app.apply_snapshot(Ok(Snapshot {
        agents: rows(ProjectHandler::Owner, 7),
        project_authority_available: false,
        ..Snapshot::default()
    }));
    assert!(app.direct_send_fence(&id("lead")).is_none());
}
