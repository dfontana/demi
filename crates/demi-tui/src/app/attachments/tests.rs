mod directors;

use super::*;
use crate::app::Focus;
use crate::app::host::{OperationError, Snapshot};
use crate::app::message::RecoveryOrigin;
use crate::app::test_support::{FakeHost, connected_app, row};
use crate::worker::{Feed, Receipt, ReceiptId, Work, Worker};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use demi_protocol::authority::{ProjectAuthority, ProjectHandler};
use demi_protocol::daemon::{Disposition, InterruptResult, Notification};
use demi_protocol::event::{AgentEvent, EventEnvelope};
use demi_protocol::ids::{Cursor, RequestId, Timestamp};
use demi_protocol::interaction::CloseOutcome;
use serde_json::json;
use std::sync::mpsc;
use std::time::Duration;

fn setup() -> (App, mpsc::Sender<Feed>) {
    let (mut app, feed) = connected_app();
    app.focus = Focus::Input;
    for agent in &mut app.agents {
        agent.attachment_writer = Some(1);
    }
    app.apply_snapshot(Ok(Snapshot {
        agents: app.agents.clone(),
        attachment_generation: Some("cache-1".into()),
        ..Snapshot::default()
    }));
    (app, feed)
}

fn file(n: usize) -> AttachmentRef {
    AttachmentRef {
        id: format!("opaque-{n}"),
        name: format!("file-{n}.png"),
        bytes: 10,
    }
}

fn attach(app: &mut App) -> AttachmentTarget {
    let target = app.attachment_import_target().unwrap();
    assert!(app.append_attachment_refs(&target, vec![file(1)]));
    target
}

// Ordinary retries below are distinct Enter taps. Tests of legacy held
// keys use raw_enter instead so no synthetic release ends the burst.
fn press(app: &mut App, key: KeyCode) {
    app.key(KeyEvent::new(key, KeyModifiers::NONE));
    if key == KeyCode::Enter {
        release_enter(app);
    }
}

fn raw_enter(app: &mut App) {
    app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
}

fn release_enter(app: &mut App) {
    app.key(KeyEvent::new_with_kind(
        KeyCode::Enter,
        KeyModifiers::NONE,
        KeyEventKind::Release,
    ));
}

fn take_send(app: &mut App) -> Submission {
    let Some(Work::Send(send)) = app.pending.take() else {
        panic!("attachment send did not queue: {}", app.notice_text());
    };
    assert!(send.attachments.is_some());
    send
}

fn receipt(
    app: &mut App,
    send: &Submission,
    key: ReceiptId,
    result: Result<Disposition, OperationError>,
) {
    app.complete_receipt(Receipt::Sent {
        key,
        id: send.id.clone(),
        result,
    });
}

fn fake_worker() -> (Worker, mpsc::Receiver<&'static str>) {
    let (events, calls) = mpsc::channel();
    let worker = Worker::start(FakeHost {
        events,
        subscribe_gate: None,
        send_gate: Default::default(),
        send_error: None,
    })
    .unwrap();
    (worker, calls)
}

#[test]
fn import_requires_exact_worker_insert_draft_and_appends_opaque_refs_only() {
    let (mut app, _feed) = setup();
    let first = attach(&mut app);
    assert_eq!(first.draft.draft_id.len(), 26);
    assert_eq!(first.draft.cache_generation, "cache-1");
    assert_eq!(first.draft.id.0, "agent-a");
    assert_eq!(app.current_attachment_refs(), &[file(1)]);
    assert_eq!(app.editor.text(), "");
    assert!(!app.append_attachment_refs(&first, vec![file(2), file(1)]));
    assert_eq!(app.current_attachment_refs().len(), 1);
    app.paste("Some text while copying");
    assert!(app.attachment_target_is_current(&first));
    press(&mut app, KeyCode::Esc);
    assert!(!app.attachment_target_is_current(&first));
    assert!(!app.append_attachment_refs(&first, vec![file(2)]));
    app.selected = Some("agent-b".into());
    app.sync_editor_agent();
    assert!(app.current_attachment_refs().is_empty());
    assert!(!app.append_attachment_refs(&first, vec![file(2)]));
    app.agents[1].role = Role::Director;
    assert!(app.attachment_import_target().is_none());
    app.selected = Some(first.draft.id.clone());
    app.sync_editor_agent();
    assert_eq!(app.current_attachment_refs(), &[file(1)]);
    assert_eq!(app.editor.text(), "Some text while copying");
}

#[test]
fn only_a_complete_bounded_batch_is_added_and_full_drafts_do_not_arm() {
    let (mut app, _feed) = setup();
    let target = app.attachment_import_target().unwrap();
    assert!(!app.append_attachment_refs(&target, (1..=9).map(file).collect()));
    assert!(app.current_attachment_refs().is_empty());
    assert!(app.append_attachment_refs(&target, (1..=8).map(file).collect()));
    assert_eq!(app.current_attachment_refs().len(), MAX_FILES);
    assert!(app.attachment_import_target().is_none());
    assert!(!app.append_attachment_refs(&target, vec![file(9)]));
    assert!(app.remove_last_attachment());
    assert_eq!(app.attachment_import_target(), Some(target));
}

#[test]
fn new_cache_generation_never_redirects_or_silently_strips_files() {
    let (mut app, _feed) = setup();
    let original = attach(&mut app);
    app.paste("A draft with files");
    for generation in ["cache-2", "cache-1"] {
        app.apply_snapshot(Ok(Snapshot {
            agents: app.agents.clone(),
            attachment_generation: Some(generation.into()),
            ..Snapshot::default()
        }));
        assert!(app.attachment_needs_reimport(&original.draft.id));
        assert!(app.attachment_import_target().is_none());
        assert!(!app.append_attachment_refs(&original, vec![file(2)]));
        press(&mut app, KeyCode::Enter);
        assert!(app.pending.is_none());
        assert_eq!(app.current_attachment_refs(), &[file(1)]);
    }
    let remove = KeyEvent::new(KeyCode::Char('d'), KeyModifiers::ALT);
    app.key(KeyEvent {
        kind: KeyEventKind::Repeat,
        ..remove
    });
    assert_eq!(app.current_attachment_refs().len(), 1);
    app.key(remove);
    assert!(app.current_attachment_refs().is_empty());
    assert_eq!(app.editor.text(), "A draft with files");
    assert_ne!(
        app.attachment_import_target().unwrap().draft.draft_id,
        original.draft.draft_id
    );
}

fn project_setup(handler: ProjectHandler) -> (App, mpsc::Sender<Feed>) {
    let (mut app, feed) = setup();
    let mut director = row("director");
    director.role = Role::Director;
    let id = app.selected.clone().unwrap();
    let mut agent = app.agents[0].clone();
    agent.parent_id = Some(director.id.clone());
    agent.project_authority = Some(ProjectAuthority {
        lead_id: id.clone(),
        director_id: director.id.clone(),
        handler,
        revision: 1,
    });
    app.apply_snapshot(Ok(Snapshot {
        agents: vec![agent, director],
        attachment_generation: Some("cache-1".into()),
        project_authority_available: true,
        live_handoff_available: true,
        ..Snapshot::default()
    }));
    app.focus = Focus::Input;
    app.direct_paint_composer(&id);
    (app, feed)
}

#[test]
fn only_confirmed_attachment_send_catches_up_the_exact_project() {
    for disposition in [
        Disposition::Sent,
        Disposition::Queued,
        Disposition::Relaunched,
    ] {
        let (mut app, _feed) = project_setup(ProjectHandler::Owner);
        app.agents[0].last_settled_turn = Some(demi_protocol::agent::SettledTurnSummary {
            turn: 2,
            status: demi_protocol::delivery::TurnStatus::Done,
            report_outcome: Some(demi_protocol::agent::ReportOutcome::Complete),
        });
        attach(&mut app);
        press(&mut app, KeyCode::Enter);
        let send = take_send(&mut app);
        let key = app.register_send(&send);
        receipt(&mut app, &send, key, Ok(disposition));
        let confirmed = disposition == Disposition::Sent;
        app.desk_read_done(
            crate::app::DeskRead::Updates(demi_protocol::project::ProjectUpdatesParams {
                director_id: "director".into(),
            }),
            Ok(crate::app::DeskReadResult::Updates(vec![
                serde_json::from_value(json!({
                    "scope": {"directorId":"director","leadId":send.id},
                    "turn":2, "latest":"files", "settledAt":1
                }))
                .unwrap(),
            ])),
        );
        assert_eq!(
            matches!(app.take_send_catch_up(), Some(Work::CatchUp(_))),
            confirmed
        );
        assert_eq!(app.current_attachment_refs().is_empty(), confirmed);
    }
}

#[test]
fn authority_drift_invalidates_import_and_send_even_after_repaint() {
    let (mut app, _feed) = project_setup(ProjectHandler::Owner);
    let original = attach(&mut app);
    let id = original.draft.id.clone();
    let mut agent = app.agent_telemetry(&id).unwrap().clone();
    assert!(original.draft.authority.is_some());
    let authority = agent.project_authority.as_mut().unwrap();
    authority.revision += 1;
    authority.handler = ProjectHandler::Director;
    app.notify(Notification::Row(agent));
    app.direct_paint_composer(&id);
    assert!(app.attachment_needs_reimport(&id));
    assert!(app.attachment_import_target().is_none());
    assert!(!app.append_attachment_refs(&original, vec![file(2)]));
    press(&mut app, KeyCode::Enter);
    assert!(app.pending.is_none());
    assert_eq!(app.current_attachment_refs(), &[file(1)]);
}

#[test]
fn missing_parent_does_not_arm_as_a_standalone_worker() {
    let (mut app, _feed) = setup();
    let mut agent = app.agents[0].clone();
    agent.parent_id = Some("unobserved-parent".into());
    app.notify(Notification::Row(agent));
    assert!(app.attachment_import_target().is_none());
}

#[test]
fn running_without_headless_launch_witness_blocks_files_but_not_literal_text() {
    for writer in [None, Some(0)] {
        let (mut app, _feed) = setup();
        let target = attach(&mut app);
        // A Running/Idle row may be releasing, protected, or from an older
        // daemon without a launch witness. None is not proof of readiness.
        let mut ready = row(&target.draft.id.0);
        ready.attachment_writer = writer;
        app.notify(Notification::Row(ready));
        assert!(!app.attachment_needs_reimport(&target.draft.id));
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(40, 22)).unwrap();
        terminal.draw(|frame| app.draw(frame)).unwrap();
        let buffer = terminal.backend().buffer();
        let footer: String = (0..40).map(|x| buffer[(x, 21)].symbol()).collect();
        assert!(footer.contains("Wait to send"), "{footer}");
        assert!(!footer.contains("Enter send"), "{footer}");
        assert!(app.attachment_import_target().is_none());
        assert!(!app.append_attachment_refs(&target, vec![file(2)]));
        app.paste("./clip.png");
        press(&mut app, KeyCode::Enter);
        assert!(app.pending.is_none());
        assert_eq!(app.current_attachment_refs(), &[file(1)]);
        assert!(app.notice_text().contains("writer not ready"));
        assert!(app.remove_last_attachment());
        press(&mut app, KeyCode::Enter);
        let Some(Work::Send(send)) = app.pending.take() else {
            panic!("literal Send blocked")
        };
        assert!(send.attachments.is_none());
        assert_eq!(send.text, "./clip.png");
    }
}

#[test]
fn isolated_launch_change_blocks_old_import_and_queued_send_without_expiring_refs() {
    let (mut app, feed) = setup();
    let target = attach(&mut app);
    press(&mut app, KeyCode::Enter);
    assert!(app.pending.is_some());
    let mut ready = app.agent_telemetry(&target.draft.id).unwrap().clone();
    ready.attachment_writer = Some(target.writer_launch + 1);
    feed.send(Feed::Note(Notification::Row(ready))).unwrap();
    let (worker, _calls) = fake_worker();
    app.pump(&worker);
    assert!(app.send_wait.is_none());
    assert!(!app.append_attachment_refs(&target, vec![file(2)]));
    assert!(!app.attachment_needs_reimport(&target.draft.id));
    let retry = app.attachment_import_target().unwrap();
    assert_eq!(retry.draft, target.draft);
    assert_ne!(retry.writer_launch, target.writer_launch);
    press(&mut app, KeyCode::Enter);
    let send = take_send(&mut app);
    assert_eq!(
        send.attachments.as_ref().unwrap().params.writer_launch,
        retry.writer_launch
    );
    assert_eq!(app.current_attachment_refs(), &[file(1)]);
}

#[test]
fn writer_round_trip_in_single_feed_drain_ends_import_attempt_but_preserves_refs() {
    let (mut app, feed) = setup();
    let old = attach(&mut app);
    let ready = app.agent_telemetry(&old.draft.id).unwrap().clone();
    let mut attached = ready.clone();
    attached.lifecycle = Lifecycle::Attached;
    for state in [attached, ready] {
        feed.send(Feed::Note(Notification::Row(state))).unwrap();
    }
    assert!(app.drain_feed());
    assert!(!app.append_attachment_refs(&old, vec![file(2)]));
    assert_eq!(app.current_attachment_refs(), &[file(1)]);
    let retry = app.attachment_import_target().unwrap();
    assert_eq!(retry.draft, old.draft);
    assert_ne!(retry, old);
    assert!(app.append_attachment_refs(&retry, vec![file(3)]));
    assert_eq!(app.current_attachment_refs(), &[file(1), file(3)]);
}

#[test]
fn writer_round_trip_while_queued_requires_a_new_enter() {
    let (mut app, feed) = setup();
    let original = attach(&mut app);
    app.paste("Still unsent");
    press(&mut app, KeyCode::Enter);
    assert!(app.pending.is_some());
    let ready = app.agent_telemetry(&original.draft.id).unwrap().clone();
    let mut parked = ready.clone();
    parked.lifecycle = Lifecycle::Parked { auto: None };
    for state in [parked, ready] {
        feed.send(Feed::Note(Notification::Row(state))).unwrap();
    }
    let (worker, calls) = fake_worker();
    app.pump(&worker);
    assert!(app.send_wait.is_none());
    assert_eq!(app.current_attachment_refs(), &[file(1)]);
    assert_eq!(app.editor.text(), "Still unsent");
    assert!(app.notice_text().contains("press Enter again"));
    press(&mut app, KeyCode::Enter);
    app.pump(&worker);
    assert_eq!(
        calls.recv_timeout(Duration::from_secs(1)).unwrap(),
        "send-attachments"
    );
}

#[test]
fn reappearing_live_handoff_capability_does_not_rearm_queued_or_copy_intent() {
    let (mut app, _feed) = project_setup(ProjectHandler::Director);
    let original = attach(&mut app);
    press(&mut app, KeyCode::Enter);
    assert!(app.pending.is_some());
    for available in [false, true] {
        app.apply_snapshot(Ok(Snapshot {
            agents: app.agents.clone(),
            attachment_generation: Some("cache-1".into()),
            project_authority_available: true,
            live_handoff_available: available,
            ..Snapshot::default()
        }));
    }
    let (worker, _calls) = fake_worker();
    app.pump(&worker);
    assert!(app.send_wait.is_none());
    assert!(!app.append_attachment_refs(&original, vec![file(2)]));
    assert_eq!(app.current_attachment_refs(), &[file(1)]);
    app.direct_paint_composer(&original.draft.id);
    press(&mut app, KeyCode::Enter);
    assert!(app.pending.is_some());
}

#[test]
fn late_owner_decision_does_not_rearm_queued_intent_when_it_closes() {
    for handler in [ProjectHandler::Owner, ProjectHandler::Director] {
        let (mut app, feed) = project_setup(handler);
        let target = attach(&mut app);
        let id = target.draft.id.clone();
        press(&mut app, KeyCode::Enter);
        assert!(app.pending.is_some());
        let ask = serde_json::from_value(
            json!({"id": "ask", "nativeId": "ask", "agentId": id, "createdAt": 1,
            "body": {"kind": "elicitation", "request": {"mode": "form", "sessionId": "test",
            "message": "question", "requestedSchema": {"type": "object", "properties": {}}}}}),
        )
        .unwrap();
        for (seq, event) in [
            AgentEvent::InteractionOpen(ask),
            AgentEvent::InteractionClose {
                request_id: RequestId::from("ask"),
                outcome: CloseOutcome::Answered,
            },
        ]
        .into_iter()
        .enumerate()
        {
            feed.send(Feed::Note(Notification::Event(EventEnvelope {
                agent_id: id.clone(),
                at: Timestamp(seq as u64),
                cursor: Cursor {
                    launch: 1,
                    seq: seq as u64,
                    idx: 0,
                },
                event,
            })))
            .unwrap();
        }
        let (worker, _calls) = fake_worker();
        app.pump(&worker);
        assert!(app.inbox.requests.is_empty(), "{handler:?}");
        assert!(app.send_wait.is_none(), "{handler:?}");
        assert!(!app.append_attachment_refs(&target, vec![file(2)]));
        assert_eq!(app.current_attachment_refs(), &[file(1)]);
        assert!(app.notice_text().contains("press Enter again"));
    }
}

#[test]
fn attachment_send_uses_only_dedicated_receipt_transport_even_without_text() {
    let (mut app, _feed) = setup();
    let target = attach(&mut app);
    press(&mut app, KeyCode::Enter);
    let Some(Work::Send(send)) = &app.pending else {
        panic!("missing send")
    };
    let params = &send.attachments.as_ref().unwrap().params;
    assert_eq!(params.draft, target.draft);
    assert_eq!(params.writer_launch, target.writer_launch);
    assert_eq!(params.attachments, vec![file(1).id]);
    assert!(params.text.is_empty());
    assert!(!app.history.contains_key(&target.draft.id));
    let (worker, calls) = fake_worker();
    app.pump(&worker);
    assert_eq!(
        calls.recv_timeout(Duration::from_secs(1)).unwrap(),
        "send-attachments"
    );
    assert_eq!(app.current_attachment_refs(), &[file(1)]);
    app.complete_receipt(
        worker
            .receipts
            .recv_timeout(Duration::from_secs(1))
            .unwrap(),
    );
    assert!(app.current_attachment_refs().is_empty());
    assert!(!app.has_attachment_draft_identity(&target.draft));
}

#[test]
fn held_busy_or_shifted_draft_at_dispatch_never_falls_back_to_send() {
    for drift in ["held", "busy", "selection"] {
        let (mut app, feed) = setup();
        let target = attach(&mut app);
        app.paste("Text");
        press(&mut app, KeyCode::Enter);
        assert!(app.pending.is_some());
        let mut row = app
            .agents
            .iter()
            .find(|row| row.id == target.draft.id)
            .unwrap()
            .clone();
        match drift {
            "held" => row.held = 1,
            "busy" => row.status = RunStatus::Thinking,
            "selection" => app.selected = Some("agent-b".into()),
            _ => unreachable!(),
        }
        feed.send(Feed::Note(Notification::Row(row))).unwrap();
        let (worker, _calls) = fake_worker();
        app.pump(&worker);
        assert!(app.pending.is_none(), "{drift}");
        assert!(app.send_wait.is_none(), "{drift}");
        assert!(!app.outbox.review_open(), "{drift}");
        assert!(app.has_attachment_refs(&target.draft.id), "{drift}");
    }
}

#[test]
fn in_flight_send_blocks_detach_and_only_exact_receipt_consumes_original_slot() {
    let (mut app, _feed) = setup();
    let target = attach(&mut app);
    app.paste("A draft with files");
    press(&mut app, KeyCode::Enter);
    assert!(!app.remove_last_attachment());
    assert_eq!(app.current_attachment_refs().len(), 1);
    let send = take_send(&mut app);
    let key = app.register_send(&send);
    assert!(!app.remove_last_attachment());
    receipt(&mut app, &send, ReceiptId(key.0 + 1), Ok(Disposition::Sent));
    assert!(app.send_wait.is_some());
    assert!(app.has_attachment_draft_identity(&target.draft));
    let mut newer_writer = app.agent_telemetry(&target.draft.id).unwrap().clone();
    newer_writer.attachment_writer = Some(target.writer_launch + 1);
    app.notify(Notification::Row(newer_writer));
    app.paste(" and a new edit");
    assert!(app.current_draft_send_pending());
    app.selected = Some("agent-b".into());
    app.sync_editor_agent();
    app.paste("Independently typed");
    receipt(&mut app, &send, key, Ok(Disposition::Sent));
    assert_eq!(app.editor.text(), "Independently typed");
    assert!(!app.has_attachment_draft_identity(&target.draft));
    app.selected = Some(target.draft.id);
    app.sync_editor_agent();
    assert!(app.current_attachment_refs().is_empty());
    assert_eq!(app.editor.text(), "A draft with files and a new edit");
}

#[test]
fn handback_before_receipt_preserves_newer_edits_and_keeps_uncertainty_guarded() {
    for accepted in [false, true] {
        let (mut app, _feed) = project_setup(ProjectHandler::Owner);
        let target = attach(&mut app);
        app.paste("Original text");
        press(&mut app, KeyCode::Enter);
        let send = take_send(&mut app);
        let key = app.register_send(&send);
        let mut agent = app.agent_telemetry(&target.draft.id).unwrap().clone();
        let authority = agent.project_authority.as_mut().unwrap();
        authority.revision += 1;
        authority.handler = ProjectHandler::Director;
        app.notify(Notification::Row(agent));
        app.paste(" and newer edits");
        receipt(
            &mut app,
            &send,
            key,
            if accepted {
                Ok(Disposition::Sent)
            } else {
                Err(OperationError::Unconfirmed(
                    "lost connection after write".into(),
                ))
            },
        );
        assert_eq!(app.editor.text(), "Original text and newer edits");
        assert_eq!(app.has_attachment_refs(&target.draft.id), !accepted);
        assert_eq!(app.chat_draft_is_unconfirmed(), !accepted);
        if !accepted {
            app.direct_paint_composer(&target.draft.id);
            press(&mut app, KeyCode::Enter);
            assert!(app.outbox.review_open());
            assert!(app.pending.is_none());
        }
    }
}

#[test]
fn refusal_keeps_draft_and_uncertainty_cannot_be_bypassed_by_edit_or_detach() {
    for result in [
        Err(OperationError::Refused("worker became busy".into())),
        Err(OperationError::Unconfirmed(
            "connection closed after request".into(),
        )),
        Ok(Disposition::Queued),
        Ok(Disposition::Relaunched),
    ] {
        let refusal = matches!(result, Err(OperationError::Refused(_)));
        let (mut app, _feed) = setup();
        let target = attach(&mut app);
        app.paste("Original text");
        press(&mut app, KeyCode::Enter);
        let send = take_send(&mut app);
        let key = app.register_send(&send);
        receipt(&mut app, &send, key, result);
        assert_eq!(app.editor.text(), "Original text");
        assert_eq!(app.current_attachment_refs(), &[file(1)]);
        assert_eq!(app.chat_draft_is_unconfirmed(), !refusal);
        if !refusal {
            app.paste(" edited");
            assert!(app.remove_last_attachment());
            assert!(app.current_attachment_refs().is_empty());
            assert!(app.attachment_check_exists(&target.draft.id));
            assert!(app.attachment_import_target().is_none());
            press(&mut app, KeyCode::Enter);
            assert!(app.pending.is_none());
            assert!(app.outbox.review_open());
        }
    }
}

#[test]
fn deletion_only_discards_the_reviewed_chat_drafts_on_a_confirmed_receipt() {
    use demi_protocol::agent::Lifecycle;
    use demi_protocol::history::RemoveResult;
    use ratatui::{Terminal, backend::TestBackend};

    for outcome in ["refusal", "unconfirmed", "newer edit", "success"] {
        let (mut app, _feed) = setup();
        let first = attach(&mut app).draft;
        app.selected = Some("agent-b".into());
        app.sync_editor_agent();
        app.editor.set_text("private stash");
        app.stash_current_prompt();
        let second = attach(&mut app).draft;
        app.agents[1].lifecycle = Lifecycle::Parked { auto: None };
        app.open_remove();
        Terminal::new(TestBackend::new(54, 28))
            .unwrap()
            .draw(|frame| app.draw(frame))
            .unwrap();
        press(&mut app, KeyCode::Enter);
        let Some(Work::Remove { id, choice }) = app.pending.take() else {
            panic!("expected the reviewed deletion");
        };
        assert_eq!(id, second.id);
        if outcome == "newer edit" {
            app.editor.set_text("new text");
            app.editor_revision += 1;
        }
        app.selected = Some(first.id.clone());
        app.sync_editor_agent();
        let result = match outcome {
            "refusal" => Err(OperationError::Refused("still busy".into())),
            "unconfirmed" => Err(OperationError::Unconfirmed("disconnected".into())),
            _ => Ok(RemoveResult {
                workspace_id: None,
                workspace_path: None,
                jj_workspace: None,
                workspace_forgotten: false,
            }),
        };
        app.removed(&id, choice, result);
        assert!(app.has_attachment_draft_identity(&first));
        assert_eq!(
            app.has_attachment_draft_identity(&second),
            outcome != "success"
        );
        assert_eq!(app.prompt_stashes.contains_key(&id), outcome != "success");
        if outcome == "newer edit" {
            assert_eq!(app.drafts[&id].editor.text(), "new text");
        }
    }
}

#[test]
fn file_only_draft_is_not_stashed_taken_back_or_lost_without_quit_confirmation() {
    let (mut app, _feed) = setup();
    let target = attach(&mut app);
    let id = target.draft.id.clone();
    app.stash_current_prompt();
    assert!(!app.has_current_stash());
    assert!(!app.queue(Work::Dequeue(id.clone())));
    assert_eq!(
        app.queue_receipt(
            &id,
            "interrupt",
            InterruptResult {
                cleared: vec!["unrelated returned text".into()],
                native_queue_warning: None,
                held_queue_warning: None,
            }
        ),
        None
    );
    assert!(
        app.issue_origins()
            .any(|origin| origin == &RecoveryOrigin::Mutation("interrupt", id.clone()))
    );
    assert!(app.editor.text().is_empty());
    app.request_quit();
    assert!(!app.quit);
    assert!(app.quit_confirmation.is_some());
    press(&mut app, KeyCode::Esc);
    assert_eq!(app.current_attachment_refs(), &[file(1)]);
}

#[test]
fn paste_refusal_consumes_enter_but_still_tracks_the_burst() {
    let (mut app, _feed) = setup();
    app.paste("draft");
    app.paste_refusal = Some(crate::terminal::PasteRefusal::InvalidUtf8);
    app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::CONTROL));
    assert!(app.attachments.fenced_enter.is_some());
    app.attachments.fenced_enter = Some(Instant::now() - Duration::from_secs(2));
    raw_enter(&mut app);
    assert!(app.paste_refusal.is_some() && app.pending.is_none());
    press(&mut app, KeyCode::Esc);
    raw_enter(&mut app);
    assert!(app.pending.is_none());
    app.paste_refusal = Some(crate::terminal::PasteRefusal::InvalidUtf8);
    release_enter(&mut app);
    assert!(app.paste_refusal.is_some() && app.pending.is_none());
    press(&mut app, KeyCode::Esc);
    raw_enter(&mut app);
    assert!(matches!(app.pending, Some(Work::Send(_))));
}

#[test]
fn followup_refusal_fences_the_file_but_shift_enter_still_edits() {
    let (mut app, _feed) = setup();
    attach(&mut app);
    app.paste("caption");
    app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT));
    raw_enter(&mut app); // Alt came up first
    assert!(app.pending.is_none());
    app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT));
    assert_eq!(app.editor.text(), "caption\n");
    raw_enter(&mut app);
    assert!(app.pending.is_none());
    release_enter(&mut app);
    raw_enter(&mut app);
    assert_eq!(
        take_send(&mut app).attachments.unwrap().params.attachments,
        [file(1).id]
    );
}

#[test]
fn attachment_payload_cannot_enter_command_followup_held_or_plain_send_paths() {
    let (mut app, _feed) = setup();
    let target = attach(&mut app);
    for text in ["/mcp", "/new", "/thinking", "!echo test"] {
        app.editor.set_text(text);
        app.editor_revision += 1;
        app.submit_input(Submission::new(
            target.draft.id.clone(),
            text.into(),
            SendMode::Auto,
            app.editor_revision,
        ));
        assert!(app.pending.is_none(), "{text}");
        assert_eq!(app.editor.text(), text);
    }
    app.editor.set_text("Plain chat text");
    let send = Submission::new(
        target.draft.id.clone(),
        app.editor.text(),
        SendMode::Auto,
        app.editor_revision,
    );
    assert!(!app.queue(Work::Send(send.clone())));
    app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT));
    assert!(app.pending.is_none());
    release_enter(&mut app);
    app.agents
        .iter_mut()
        .find(|row| row.id == target.draft.id)
        .unwrap()
        .held = 1;
    press(&mut app, KeyCode::Enter);
    assert!(app.pending.is_none());
    assert!(!app.outbox.review_open());
    assert_eq!(app.editor.text(), send.text);
    assert_eq!(app.current_attachment_refs(), &[file(1)]);
}
