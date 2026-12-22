use super::*;
use crate::app::{Link, LinkState, SendMode, Snapshot, test_support::row};
use crossterm::event::KeyModifiers;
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
            quiet_supported: true,
            quiet_take_supported: true,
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
        .chunks(usize::from(width).max(1))
        .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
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

fn take(app: &mut App) -> String {
    press(app, " p");
    paint_app(app, 40, 22);
    press(app, "h");
    let Some(Work::ProjectTransfer {
        lead,
        operation_id,
        command: TransferCommand::TakeQuiet(params),
    }) = app.pending.take()
    else {
        panic!("expected guarded Take")
    };
    assert_eq!(lead, id("lead"));
    assert_eq!(params.lead_id, lead);
    assert_eq!(params.director_id, id("director"));
    assert_eq!(params.expected_revision, 7);
    assert_eq!(params.operation_id, operation_id);
    assert_eq!(params.expected_open_request_id, None);
    operation_id
}

fn handback(app: &mut App) -> String {
    press(app, " p");
    paint_app(app, 40, 22);
    press(app, "h");
    let Some(Work::ProjectTransfer {
        lead,
        operation_id,
        command: TransferCommand::HandbackQuiet(params),
    }) = app.pending.take()
    else {
        panic!("expected quiet Hand back")
    };
    assert_eq!(lead, id("lead"));
    assert_eq!(params.lead_id, lead);
    assert_eq!(params.director_id, id("director"));
    assert_eq!(params.operation_id, operation_id);
    operation_id
}

fn paint_review(app: &mut App, request: &str) {
    app.inbox.requests = vec![self::request(request, "worker")];
    press(app, " p");
    paint_app(app, 40, 22);
    press(app, "h");
    let Some(Work::ProjectAuthority(read)) = app.take_direct_read() else {
        panic!("expected an exact read before review");
    };
    assert_eq!(read.params.lead_id, id("lead"));
    assert_eq!(read.intent, Intent::ReviewTake(RequestId::from(request)));
    app.direct_read_completed(
        read,
        Ok(ProjectAuthorityResult {
            authority: app.project_authority_for(&id("lead")),
            // Report a different request first. It must not replace the reviewed one.
            pending_requests: vec!["other-request".into(), request.into()],
            receipt: None,
            confirmed_outcome: None,
            queued_notice_ids: vec![],
            protected_members: vec![],
        }),
    );
}

#[test]
fn project_toggle_takes_over_then_hands_back_the_same_painted_project() {
    let mut app = app(ProjectHandler::Director);
    app.selected = Some(id("worker"));
    app.editor_agent = app.selected.clone();
    app.editor.set_text("keep the chat draft");
    press(&mut app, " p");
    press(&mut app, "h");
    assert!(app.pending.is_none(), "unpainted suffix may not transfer");
    let compact_menu = |app: &mut App, action: &str, handler: &str| {
        for (width, height) in [(40, 22), (54, 28)] {
            let view = paint_app(app, width, height);
            let scope = view.lines().find_map(|row| {
                row.split_once("Space p · Project")
                    .map(|(_, scope)| scope.trim())
            });
            assert!(
                scope.is_some_and(|s| s == "lead" || s.starts_with("lead ·")),
                "{view}"
            );
            if width == 54 {
                assert_eq!(scope, Some(format!("lead · {handler}").as_str()), "{view}");
            }
            assert!(view.contains(&format!("h  {action}")), "{view}");
            for extra in ["Project · lead", "ID · lead", "Return with note"] {
                assert!(!view.contains(extra), "unexpected {extra}: {view}");
            }
        }
    };
    compact_menu(&mut app, "Take over", "Director handling");
    app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    let operation_id = take(&mut app);
    assert!(!app.direct_has_dialog());
    assert!(app.direct_transfer_dispatchable(&id("lead"), &operation_id));
    app.key(KeyEvent::new_with_kind(
        KeyCode::Char('h'),
        KeyModifiers::NONE,
        KeyEventKind::Repeat,
    ));
    assert!(app.pending.is_none() && app.take_direct_read().is_none());
    app.direct_transfer_completed(
        id("lead"),
        operation_id.clone(),
        Ok(TransferReceipt {
            operation_id,
            authority: authority(ProjectHandler::Owner, 8),
            disposition: TransferDisposition::Applied,
            note_status: None,
        }),
    );
    assert!(app.notice_text().contains("Took over lead."));
    app.agents = rows(ProjectHandler::Owner, 8);
    press(&mut app, " p");
    compact_menu(&mut app, "Hand back", "You handling");
    app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    let operation_id = handback(&mut app);
    let transfer = &app.direct.transfers[&id("lead")];
    assert_eq!(transfer.before.revision, 8);
    assert!(!app.direct_has_dialog());
    app.direct_transfer_completed(
        id("lead"),
        operation_id.clone(),
        Ok(TransferReceipt {
            operation_id,
            authority: authority(ProjectHandler::Director, 9),
            disposition: TransferDisposition::Applied,
            note_status: None,
        }),
    );
    assert!(app.notice_text().contains("Handed back lead."));
    assert_eq!(app.focus, Focus::Transcript);
    assert_eq!(app.selected, Some(id("worker")));
    assert_eq!(app.editor.text(), "keep the chat draft");
    assert!(!app.direct_has_dialog());
}

#[test]
fn takeover_copy_never_suggests_an_unsupported_write_or_doubles_title_punctuation() {
    let mut app = app(ProjectHandler::Director);
    app.direct.quiet_take_supported = false;
    assert!(app.direct_send_fence(&id("worker")).is_none());
    let notice = app.notice_text();
    assert!(
        notice.contains("up-to-date daemon") && !notice.contains("Space p h"),
        "{notice}"
    );
    assert_eq!(
        transfer_confirmation("Handed back", "Explore coffee roasting."),
        "Handed back Explore coffee roasting."
    );
    assert_eq!(
        transfer_confirmation("Took over", "Atlas"),
        "Took over Atlas."
    );
}

#[test]
fn quiet_chord_rejects_drift_pending_requests_resize_and_legacy_capability() {
    for (case, handler) in [
        ("drift", ProjectHandler::Owner),
        ("drift", ProjectHandler::Director),
        ("resize", ProjectHandler::Owner),
        ("narrow", ProjectHandler::Owner),
        ("narrow", ProjectHandler::Director),
        ("pending", ProjectHandler::Owner),
        ("legacy", ProjectHandler::Owner),
        ("legacy", ProjectHandler::Director),
    ] {
        let mut app = app(handler);
        app.selected = Some(id("worker"));
        if case == "legacy" {
            app.direct.quiet_supported = false;
            app.direct.quiet_take_supported = false;
        }
        press(&mut app, " p");
        paint_app(&mut app, if case == "narrow" { 23 } else { 40 }, 22);
        match case {
            "drift" => {
                app.agents = rows(
                    if handler == ProjectHandler::Owner {
                        ProjectHandler::Director
                    } else {
                        ProjectHandler::Owner
                    },
                    8,
                )
            }
            "resize" => app.terminal_resized(),
            "pending" => app.inbox.requests = vec![request("must-decide", "worker")],
            _ => {}
        }
        press(&mut app, "h");
        assert!(
            app.pending.is_none() && app.take_direct_read().is_none(),
            "{case}"
        );
        assert!(!app.direct_has_dialog(), "{case}");
        match case {
            "drift" => assert!(app.notice_text().contains("Context changed")),
            "legacy" => assert!(app.notice_text().contains("unavailable on this daemon")),
            "pending" => assert!(app.notice_text().contains("resolve the pending request")),
            _ => {}
        }
    }
}

#[test]
fn queued_quiet_handback_loses_dispatch_authority_after_watch_drift() {
    let mut app = app(ProjectHandler::Owner);
    app.authoritative_snapshot_received = true;
    press(&mut app, " p");
    paint_app(&mut app, 40, 22);
    press(&mut app, "h");
    let Some(Work::ProjectTransfer {
        lead, operation_id, ..
    }) = app.pending.take()
    else {
        panic!("expected queued quiet command");
    };
    assert!(app.direct_transfer_dispatchable(&lead, &operation_id));
    // A lagged subscription may have stale rows before the new snapshot starts.
    app.link.state = Link::Down(std::time::Instant::now());
    assert!(!app.direct_transfer_dispatchable(&lead, &operation_id));
}

#[test]
fn lost_quiet_handback_is_exact_check_only_and_never_retries_after_reconnect() {
    let mut app = app(ProjectHandler::Owner);
    app.selected = Some(id("worker"));
    let operation_id = handback(&mut app);
    app.direct_transfer_completed(
        id("lead"),
        operation_id.clone(),
        Err(OperationError::Unconfirmed("reply lost".into())),
    );
    assert!(app.notice_text().contains("Check transfer for lead"));
    app.direct_disconnected();
    app.direct_snapshot(true);
    app.direct.quiet_supported = true;
    app.agents = rows(ProjectHandler::Director, 8);
    assert!(app.take_direct_read().is_none() && app.pending.is_none());
    press(&mut app, " p");
    let view = paint_app(&mut app, 40, 22);
    assert!(
        !view.contains("h  Hand back") && !view.contains("h  Take over"),
        "{view}"
    );
    press(&mut app, "h");
    assert!(app.pending.is_none());
    app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    let read = status_read(&mut app, "Check transfer", Some(&operation_id));
    let current = authority(ProjectHandler::Director, 8);
    app.direct_read_completed(
        read,
        Ok(ProjectAuthorityResult {
            authority: Some(current.clone()),
            receipt: Some(TransferReceipt {
                operation_id,
                authority: current,
                disposition: TransferDisposition::Applied,
                note_status: None,
            }),
            pending_requests: vec![],
            confirmed_outcome: None,
            queued_notice_ids: vec![],
            protected_members: vec![],
        }),
    );
    let view = paint_app(&mut app, 40, 22);
    assert!(
        view.contains("Recorded operation:") && !view.contains("Earlier delivery"),
        "{view}"
    );
    assert!(app.pending.is_none());
    assert_eq!(app.selected, Some(id("worker")));
}

#[test]
fn retired_aliases_never_submit_or_open_a_review() {
    let mut app = app(ProjectHandler::Director);
    app.selected = Some(id("worker"));
    press(&mut app, " a");
    let view = paint_app(&mut app, 40, 22);
    assert!(
        !view.contains("Take over")
            && !view.contains("h  Hand back")
            && view.contains("d  Delete…"),
        "{view}"
    );
    press(&mut app, "ht");
    assert!(app.pending.is_none() && !app.direct_has_dialog());
    app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    press(&mut app, " p");
    paint_app(&mut app, 40, 22);
    press(&mut app, "d");
    assert!(app.pending.is_none() && !app.direct_has_dialog());
    app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    app.agents = rows(ProjectHandler::Owner, 8);
    press(&mut app, " p");
    paint_app(&mut app, 40, 22);
    press(&mut app, "r");
    assert!(app.pending.is_none() && app.take_direct_read().is_none() && !app.direct_has_dialog());
}

#[test]
fn pending_take_reviews_the_exact_request_and_uses_the_guarded_method() {
    let mut app = app(ProjectHandler::Director);
    app.selected = Some(id("worker"));
    paint_review(&mut app, "first-request");
    app.key(enter());
    assert!(
        app.pending.is_none(),
        "nothing confirmed before the review renders"
    );
    let view = paint_app(&mut app, 40, 22);
    assert!(
        view.contains("Take over this project?")
            && view.contains("Reviewed request: first-request")
            && view.contains("director → You")
            && view.contains("Enter take over"),
        "{view}"
    );
    app.key(enter());
    let Some(Work::ProjectTransfer {
        lead,
        operation_id,
        command: TransferCommand::TakeQuiet(params),
    }) = app.pending.take()
    else {
        panic!("reviewed Take must use the guarded endpoint too");
    };
    assert_eq!(
        params.expected_open_request_id,
        Some("first-request".into())
    );
    assert_eq!(params.expected_revision, 7);
    app.direct_transfer_completed(
        lead,
        operation_id.clone(),
        Ok(TransferReceipt {
            operation_id,
            authority: authority(ProjectHandler::Owner, 8),
            disposition: TransferDisposition::Applied,
            note_status: None,
        }),
    );
    assert!(!app.direct_has_dialog());
    assert_eq!(app.selected, Some(id("worker")));
    assert!(app.pending.is_none());
}

#[test]
fn pending_take_cannot_be_retargeted_by_a_new_request_or_queued_after_it_closes() {
    let mut app = app(ProjectHandler::Director);
    app.inbox.requests = vec![request("first", "worker")];
    press(&mut app, " p");
    paint_app(&mut app, 40, 22);
    press(&mut app, "h");
    let Some(Work::ProjectAuthority(read)) = app.take_direct_read() else {
        panic!("expected review read");
    };
    app.inbox.requests = vec![request("second", "worker")];
    app.direct_read_completed(
        read,
        Ok(ProjectAuthorityResult {
            authority: Some(authority(ProjectHandler::Director, 7)),
            pending_requests: vec!["second".into()],
            receipt: None,
            confirmed_outcome: None,
            queued_notice_ids: vec![],
            protected_members: vec![],
        }),
    );
    let view = paint(&mut app, 40, 22);
    assert!(view.contains("Nothing submitted;"), "{view}");
    assert!(app.pending.is_none());
    app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));

    paint_review(&mut app, "first");
    paint(&mut app, 40, 22);
    app.inbox.requests.clear();
    app.key(enter());
    assert!(app.pending.is_none());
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
    assert!(
        app.direct_composer_hint()
            .unwrap()
            .contains("Send unavailable")
    );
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
    paint_review(&mut app, "one");
    assert!(app.handle_direct_key(enter()));
    assert!(app.pending.is_none());
    for (w, h) in [(40, 22), (40, 40), (54, 28), (80, 24), (120, 24)] {
        let painted = paint(&mut app, w, h);
        assert!(
            painted.contains("Take over this project?"),
            "{w}×{h}: {painted}"
        );
        assert!(painted.contains("Enter take"), "{w}×{h}: {painted}");
    }
    app.direct_disconnected();
    app.direct_snapshot(true);
    paint(&mut app, 54, 28);
    assert!(app.handle_direct_key(enter()));
    assert!(app.pending.is_none());
    assert!(paint(&mut app, 54, 28).contains("Scope changed"));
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
        queued_notice_ids: vec![],
        protected_members: vec![],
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
fn historical_delivery_is_read_only_and_separate_from_current_handler() {
    let mut app = app(ProjectHandler::Owner);
    let read = status_read(&mut app, "Handler status", None);
    app.direct_read_completed(
        read,
        Ok(ProjectAuthorityResult {
            authority: Some(authority(ProjectHandler::Owner, 7)),
            receipt: Some(TransferReceipt {
                operation_id: "historical".into(),
                authority: authority(ProjectHandler::Director, 6),
                disposition: TransferDisposition::Applied,
                note_status: Some(ReturnNoteStatus::Unconfirmed),
            }),
            pending_requests: vec![],
            confirmed_outcome: None,
            queued_notice_ids: vec![],
            protected_members: vec![],
        }),
    );
    let view = paint_app(&mut app, 40, 22);
    assert!(
        view.contains("Current on read: You · revision 7.")
            && view.contains("Earlier delivery: unconfirmed."),
        "{view}"
    );
    app.key(enter());
    assert!(app.pending.is_none());
}

#[test]
fn lost_handback_status_has_independent_proof_after_replacement_or_retake() {
    for replace_director in [false, true] {
        let mut app = app(ProjectHandler::Owner);
        app.selected = Some(id("worker"));
        app.editor_agent = app.selected.clone();
        app.editor.set_text("keep my chat draft");
        let operation = handback(&mut app);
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
            note_status: None,
        };
        app.direct_read_completed(
            read,
            Ok(ProjectAuthorityResult {
                authority: Some(current.clone()),
                receipt: Some(receipt.clone()),
                pending_requests: vec![],
                confirmed_outcome: None,
                queued_notice_ids: vec![],
                protected_members: vec![],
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
            queued_notice_ids: vec![],
            protected_members: vec![],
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
fn quit_counts_exact_transfer_even_after_dispatch_progress_ends() {
    use crossterm::event::MouseButton;
    let mut app = app(ProjectHandler::Owner);
    app.agents[1].name = "long-recipient-名".repeat(16);
    app.editor_agent = app.selected.clone();
    app.editor.set_text("secret chat draft");
    press(&mut app, " p");
    paint_app(&mut app, 54, 28);
    press(&mut app, "h");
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
    press(&mut app, " p");
    paint_app(&mut app, 40, 22);
    press(&mut app, "h");
    assert!(!app.direct_has_dialog());
    assert!(app.notice_text().contains("resolve the pending request"));
    app.key(enter());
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
fn agent_interrupt_rechecks_the_project_handler_before_dispatch() {
    let mut app = app(ProjectHandler::Director);
    app.agents[1].status = demi_protocol::agent::RunStatus::Tool;
    press(&mut app, " ax");
    let work = app.pending.take().unwrap();
    assert!(matches!(&work, Work::Interrupt { id, .. } if id.0 == "lead"));
    app.agents = rows(ProjectHandler::Owner, 8);
    app.agents[1].status = demi_protocol::agent::RunStatus::Tool;
    assert!(!app.allow_reviewed_dispatch(&work));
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
fn delegated_shared_send_requires_current_painted_exact_recipient() {
    let mut app = app(ProjectHandler::Director);
    app.direct.live_supported = true;
    app.selected = Some(id("worker"));
    app.editor_agent = app.selected.clone();
    app.inbox.requests = vec![request("lead-decision", "lead")];
    for (width, height) in [(40, 22), (54, 28), (120, 24)] {
        let display = paint_app(&mut app, width, height);
        assert!(display.contains("To worker"), "{display}");
        assert!(display.contains("Director handling"), "{display}");
        assert!(
            display.contains("Shared reply + prompt excerpt"),
            "{display}"
        );
        assert!(!display.contains("Send unavailable"), "{display}");
        assert_eq!(
            app.direct_send_admission(&id("worker")),
            Ok(Some(fence(&authority(ProjectHandler::Director, 7))))
        );
    }
    assert!(app.direct_send_admission(&id("other")).is_err());
    // A decision on this target still blocks Send, unlike a sibling decision.
    app.inbox
        .requests
        .push(request("worker-decision", "worker"));
    assert!(app.direct_send_admission(&id("worker")).is_err());
    app.inbox.requests.pop();
    app.submit_input(Submission::new(
        id("worker"),
        "steer".into(),
        SendMode::Steer,
        0,
    ));
    let Some(Work::Send(submission)) = app.pending.take() else {
        panic!("expected exact delegated send");
    };
    assert_eq!(
        submission.authority,
        Some(fence(&authority(ProjectHandler::Director, 7)))
    );
    app.agents = rows(ProjectHandler::Owner, 8);
    assert!(!app.direct_valid_send_fence(&submission));
    assert!(app.direct_send_admission(&id("worker")).is_err());
    app.direct.live_supported = false;
    app.agents = rows(ProjectHandler::Director, 7);
    assert!(!app.direct_valid_send_fence(&submission));
}

#[test]
fn carried_owner_draft_cannot_be_shared_before_the_new_handler_is_painted() {
    const DRAFT: &str = "draft written while I was handling";
    let mut app = app(ProjectHandler::Owner);
    app.direct.live_supported = true;
    app.editor_agent = app.selected.clone();
    press(&mut app, "i");
    app.editor.set_text(DRAFT);
    let view = paint_app(&mut app, 40, 22);
    assert!(view.contains("You handling"), "{view}");
    assert!(!view.contains("Shared reply"), "{view}");
    assert!(app.direct_send_admission(&id("lead")).is_ok());

    // The handback row arrives before the next draw. The last visible paint
    // was owner-private; even Enter in the original draft must not send it.
    app.agents = rows(ProjectHandler::Director, 8);
    app.key(enter());
    assert!(app.pending.is_none());
    assert_eq!(app.editor.text(), DRAFT);
    assert!(app.notice_text().contains("Review the current handler"));

    let clipped = paint_app(&mut app, 25, 22);
    assert!(
        !clipped.contains("Shared reply + prompt excerpt"),
        "{clipped}"
    );
    app.key(enter());
    assert!(app.pending.is_none());
    assert_eq!(app.editor.text(), DRAFT);
    assert!(app.notice_text().contains("Enlarge terminal"));

    let view = paint_app(&mut app, 40, 22);
    assert!(view.contains("To lead"), "{view}");
    assert!(view.contains("Director handling"), "{view}");
    assert!(view.contains("Shared reply + prompt excerpt"), "{view}");
    assert!(app.pending.is_none(), "painting cannot submit a draft");
    app.key(KeyEvent::new_with_kind(
        KeyCode::Enter,
        KeyModifiers::NONE,
        KeyEventKind::Repeat,
    ));
    assert!(
        app.pending.is_none(),
        "held Enter cannot commit after repaint"
    );
    app.key(enter());
    let Some(Work::Send(submission)) = app.pending.take() else {
        panic!("explicit Enter after the new audience paint should send");
    };
    assert_eq!(submission.text, DRAFT);
    assert_eq!(
        submission.authority,
        Some(fence(&authority(ProjectHandler::Director, 8)))
    );
}

#[test]
fn live_handback_requires_painted_consequence_and_keeps_decisions_and_draft() {
    let mut app = app(ProjectHandler::Owner);
    app.direct.live_supported = true;
    app.editor_agent = app.selected.clone();
    app.editor.set_text("keep this draft");
    app.inbox.requests = vec![request("one", "worker")];
    press(&mut app, " ph");
    assert!(app.pending.is_none());
    let clipped = paint_app(&mut app, 40, 4);
    assert!(!clipped.contains("open decisions stay with you"));
    press(&mut app, "h");
    assert!(
        app.pending.is_none(),
        "partially painted command must not dispatch"
    );
    for (width, height) in [(40, 22), (54, 28), (120, 24)] {
        let view = paint_app(&mut app, width, height);
        let display = view.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(
            display.contains("Hand back · director reuses this context"),
            "{view}"
        );
        assert!(
            display.contains("Private replies and open decisions stay with you."),
            "{view}"
        );
    }
    app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(app.pending.is_none());
    assert_eq!(app.editor.text(), "keep this draft");
    press(&mut app, " p");
    paint_app(&mut app, 40, 22);
    press(&mut app, "h");
    let Some(Work::ProjectTransfer {
        lead,
        operation_id,
        command: TransferCommand::HandbackLive(params),
    }) = app.pending.take()
    else {
        panic!("expected live Hand back despite the open decision");
    };
    assert_eq!(params.expected_revision, 7);
    assert!(app.direct_transfer_dispatchable(&lead, &operation_id));
    app.direct.live_supported = false;
    assert!(!app.direct_transfer_dispatchable(&lead, &operation_id));
    app.direct.live_supported = true;
    app.direct_transfer_completed(
        lead,
        operation_id.clone(),
        Ok(TransferReceipt {
            operation_id,
            authority: authority(ProjectHandler::Director, 8),
            disposition: TransferDisposition::Applied,
            note_status: None,
        }),
    );
    assert!(app.notice_text().contains("Handed back lead."));
    assert_eq!(app.inbox.requests[0].id, RequestId::from("one"));
    assert_eq!(app.editor.text(), "keep this draft");
}

#[test]
fn live_handback_notice_keeps_the_receipt_fitting_at_narrow_width() {
    for (width, expand) in [(40, true), (54, false)] {
        let mut app = app(ProjectHandler::Owner);
        app.direct.live_supported = true;
        press(&mut app, " p");
        paint_app(&mut app, width, 22);
        press(&mut app, "h");
        let Some(Work::ProjectTransfer {
            lead,
            operation_id,
            command: TransferCommand::HandbackLive(_),
        }) = app.pending.take()
        else {
            panic!("expected live Hand back");
        };
        app.direct_transfer_completed(
            lead,
            operation_id.clone(),
            Ok(TransferReceipt {
                operation_id,
                authority: authority(ProjectHandler::Director, 8),
                disposition: TransferDisposition::Applied,
                note_status: None,
            }),
        );
        let view = paint_app(&mut app, width, 22);
        assert!(view.contains("Handed back lead."), "{view}");
        assert_eq!(
            view.contains("Earlier work stays private."),
            !expand,
            "{view}"
        );
        if expand {
            assert_eq!(app.notice_text(), "Handed back lead.");
            press(&mut app, " cn");
            let view = paint_app(&mut app, width, 22);
            assert!(view.contains("Earlier work stays private."), "{view}");
        }
    }
}

#[test]
fn handler_status_shows_exact_still_protected_members_and_refreshes_without_a_write() {
    let mut app = app(ProjectHandler::Director);
    app.direct.live_supported = true;
    let read = status_read(&mut app, "Handler status", None);
    let mut status = ProjectAuthorityResult {
        authority: Some(authority(ProjectHandler::Director, 7)),
        receipt: None,
        pending_requests: vec![],
        confirmed_outcome: None,
        queued_notice_ids: vec![],
        protected_members: vec![id("lead"), id("worker")],
    };
    app.direct_read_completed(read, Ok(status.clone()));
    let view = paint_app(&mut app, 54, 28);
    assert!(view.contains("Still finishing privately: lead"), "{view}");
    assert!(view.contains("Still finishing privately: worker"), "{view}");
    assert!(
        view.contains("Send separately after it settles, or take over."),
        "{view}"
    );
    assert!(!view.contains("Still finishing privately: other"), "{view}");
    assert!(app.pending.is_none());
    app.key(enter());
    let Some(Work::ProjectAuthority(read)) = app.take_direct_read() else {
        panic!("Enter in status only refreshes");
    };
    assert_eq!(read.params.lead_id, id("lead"));
    status.protected_members.clear();
    app.direct_read_completed(read, Ok(status));
    assert!(!paint_app(&mut app, 54, 28).contains("Still finishing privately"));
    assert!(app.pending.is_none());
}

#[test]
fn archive_take_requires_explicit_review_and_binds_queued_replies_and_requests() {
    let mut app = app(ProjectHandler::Director);
    app.direct.live_supported = true;
    app.inbox.requests = vec![request("z-worker", "worker"), request("a-lead", "lead")];
    let read = status_read(&mut app, "Handler status", None);
    app.direct_read_completed(
        read,
        Ok(ProjectAuthorityResult {
            authority: Some(authority(ProjectHandler::Director, 7)),
            receipt: None,
            pending_requests: vec!["z-worker".into(), "a-lead".into()],
            confirmed_outcome: None,
            queued_notice_ids: vec!["notice-a".into(), "notice-b".into()],
            protected_members: vec![],
        }),
    );
    press(&mut app, "a");
    assert!(matches!(
        app.direct.dialog.as_ref().unwrap().screen,
        Screen::ArchiveOffer { .. }
    ));
    assert!(paint(&mut app, 54, 28).contains("review archive & take"));
    app.key(enter());
    assert!(app.pending.is_none());
    press(&mut app, "a");
    app.key(enter());
    assert!(app.pending.is_none(), "unpainted review must not commit");
    let view = paint(&mut app, 54, 28);
    assert!(view.contains("Archive replies and take over?"), "{view}");
    assert!(view.contains("Queued replies"), "{view}");
    assert!(
        view.contains("Reviewed request") && view.contains("a-lead"),
        "{view}"
    );
    assert!(
        view.contains("Also open") && view.contains("z-worker"),
        "{view}"
    );
    assert!(
        view.contains("permanently removes the queued reply text"),
        "{view}"
    );
    app.key(enter());
    let Some(Work::ProjectTransfer {
        lead,
        operation_id,
        command: TransferCommand::TakeArchive(params),
    }) = app.pending.take()
    else {
        panic!("expected reviewed Archive & Take");
    };
    assert_eq!(params.take.lead_id, lead);
    assert_eq!(params.take.director_id, id("director"));
    assert_eq!(params.take.expected_revision, 7);
    assert_eq!(
        params.take.expected_open_request_id,
        Some(RequestId::from("a-lead"))
    );
    assert_eq!(params.expected_notice_ids, ["notice-a", "notice-b"]);
    assert_eq!(
        params.expected_request_ids,
        [RequestId::from("a-lead"), RequestId::from("z-worker")]
    );
    assert!(app.direct_transfer_dispatchable(&lead, &operation_id));
    app.direct.live_supported = false;
    assert!(!app.direct_transfer_dispatchable(&lead, &operation_id));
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
