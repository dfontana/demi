use super::*;
use crate::app::desk::tests::{key, paint, populated};
use crate::worker::{Completion, Feed, Receipt, ReceiptId};
use crossterm::event::{KeyEventKind, KeyModifiers};
use demi_protocol::agent::{ReportOutcome, RunStatus, SettledTurnSummary};
use demi_protocol::authority::ProjectHandler;
use demi_protocol::daemon::Disposition;
use demi_protocol::delivery::TurnStatus;
use demi_protocol::project::ProjectScope;
use std::sync::mpsc;

fn row(lead: &str, delivery: &str, turn: u32) -> ProjectUpdate {
    ProjectUpdate {
        scope: ProjectScope {
            director_id: "director".into(),
            lead_id: lead.into(),
        },
        latest: delivery.into(),
        turn,
        settled_at: Timestamp(10),
        checkpoint: None,
    }
}

fn chat(target: &str, handler: ProjectHandler) -> (App, mpsc::Sender<Feed>) {
    let mut app = populated();
    let (tx, rx) = mpsc::channel();
    app.link.feed = Some(rx);
    app.direct.supported = true;
    app.direct.fresh = true;
    app.direct.live_supported = true;
    for agent in &mut app.agents[1..] {
        agent.project_authority = Some(ProjectAuthority {
            director_id: "director".into(),
            lead_id: if agent.id.0 == "worker" {
                "lead-a".into()
            } else {
                agent.id.clone()
            },
            revision: 1,
            handler,
        });
        agent.last_settled_turn = Some(SettledTurnSummary {
            turn: 3,
            status: TurnStatus::Done,
            report_outcome: Some(ReportOutcome::Complete),
        });
    }
    app.selected = Some(target.into());
    app.sync_editor_agent();
    app.paste("Please check the export");
    (app, tx)
}

fn enter(app: &mut App) {
    paint(app, 120, 24);
    app.key(key(KeyCode::Enter));
    app.key(KeyEvent::new_with_kind(
        KeyCode::Enter,
        KeyModifiers::NONE,
        KeyEventKind::Release,
    ));
}

fn dispatch(app: &mut App) -> ReceiptId {
    let Some(Work::Send(send)) = app.pending.take() else {
        panic!("Send not queued: {}", app.notice_text());
    };
    app.register_send(&send)
}

fn finish(app: &mut App, key: ReceiptId, result: OperationResult<Disposition>) {
    app.complete_receipt(Receipt::Sent {
        key,
        id: "lead-a".into(),
        result,
    });
}

fn checkpoint(app: &mut App) -> AckUpdatesParams {
    let Some(Work::CatchUp(request)) = app.take_send_catch_up() else {
        panic!("no catch-up")
    };
    request
}

#[test]
fn busy_steer_pins_before_dispatch_and_never_advances_the_new_chat() {
    let (mut app, _feed) = chat("lead-a", ProjectHandler::Director);
    app.agents[1].status = RunStatus::Thinking;
    let original = row("lead-a", "original", 3);
    app.desk_updates_loaded("director".into(), Ok(vec![original.clone()]));
    enter(&mut app);
    assert!(app.take_send_catch_up().is_none());
    app.agents[1].last_settled_turn.as_mut().unwrap().turn = 4;
    let latest = row("lead-a", "later", 4);
    app.desk_updates_loaded(
        "director".into(),
        Ok(vec![latest.clone(), row("lead-b", "other", 1)]),
    );
    let key = dispatch(&mut app);
    app.selected = Some("lead-b".into());
    app.sync_editor_agent();
    app.paste("A different draft");
    app.complete_receipt(Receipt::Sent {
        key,
        id: "lead-b".into(),
        result: Ok(Disposition::Sent),
    });
    assert!(app.take_send_catch_up().is_none());
    finish(&mut app, key, Ok(Disposition::Sent));
    let request = checkpoint(&mut app);
    assert_eq!(request.observed[0].delivery_id, original.latest);
    assert!(!app.mutation_pending());
    let result = Ok(DeskWriteResult::Acknowledged(request.observed.clone()));
    app.complete(Completion::CaughtUp(request, result));
    assert_eq!(app.desk_update_count(), Some(2));
    assert_eq!(app.selected, Some("lead-b".into()));
    assert_eq!(app.editor.text(), "A different draft");
    finish(&mut app, key, Ok(Disposition::Sent));
    assert!(app.take_send_catch_up().is_none());
}

#[test]
fn cold_or_stale_index_can_only_resolve_a_preexisting_report_in_the_exact_project() {
    for cached in [false, true] {
        let (mut app, _feed) = chat("lead-a", ProjectHandler::Owner);
        app.agents[1].lightweight_name_revision = Some(1);
        app.agents[1]
            .last_settled_turn
            .as_mut()
            .unwrap()
            .report_outcome = Some(ReportOutcome::Chat);
        if cached {
            app.desk_updates_loaded("director".into(), Ok(vec![row("lead-a", "older", 1)]));
        }
        enter(&mut app);
        let key = dispatch(&mut app);
        finish(&mut app, key, Ok(Disposition::Relaunched));
        assert!(app.take_send_catch_up().is_none());
        let mut foreign = row("lead-a", "wrong director", 3);
        foreign.scope.director_id = "peer".into();
        app.desk_updates_loaded(
            "director".into(),
            Ok(vec![
                row("lead-b", "other", 3),
                foreign,
                row("lead-a", "before", 2),
            ]),
        );
        let params = checkpoint(&mut app);
        assert_eq!(params.director_id, "director".into());
        assert_eq!(
            params.observed,
            [ObservedUpdate {
                lead_id: "lead-a".into(),
                delivery_id: "before".into()
            }]
        );
    }
}

#[test]
fn a_superseded_cold_report_is_not_addressable_and_its_replacement_is_never_acked() {
    for cached in [false, true] {
        let (mut app, _feed) = chat("lead-a", ProjectHandler::Director);
        if cached {
            app.desk_updates_loaded("director".into(), Ok(vec![row("lead-a", "older", 1)]));
        }
        enter(&mut app);
        let key = dispatch(&mut app);
        finish(&mut app, key, Ok(Disposition::Sent));
        app.desk_updates_loaded("director".into(), Ok(vec![row("lead-a", "too late", 4)]));
        if cached {
            assert_eq!(checkpoint(&mut app).observed[0].delivery_id, "older".into());
        }
        assert!(app.take_send_catch_up().is_none());
        assert_eq!(app.desk_update_count(), Some(1));
    }
}

#[test]
fn cold_lookup_is_single_use_and_cannot_outlive_its_authority() {
    for failed in [false, true] {
        let (mut app, _feed) = chat("lead-a", ProjectHandler::Owner);
        enter(&mut app);
        let key = dispatch(&mut app);
        finish(&mut app, key, Ok(Disposition::Sent));
        if failed {
            app.desk_updates_loaded("director".into(), Err("lost".into()));
        } else {
            app.agents[1].project_authority.as_mut().unwrap().revision += 1;
        }
        app.desk_updates_loaded("director".into(), Ok(vec![row("lead-a", "original", 3)]));
        assert!(app.take_send_catch_up().is_none());
        assert!(app.editor.text().is_empty() && !app.chat_draft_is_unconfirmed());
    }
}

#[test]
fn general_worker_and_unproven_or_changed_lead_cannot_ack() {
    for target in ["director", "worker", "lead-a"] {
        let (mut app, _feed) = chat(target, ProjectHandler::Owner);
        if target == "lead-a" {
            app.agents[1].last_settled_turn = None;
        } else {
            app.desk_updates_loaded("director".into(), Ok(vec![row("lead-a", "report", 3)]));
        }
        enter(&mut app);
        let key = dispatch(&mut app);
        app.complete_receipt(Receipt::Sent {
            key,
            id: target.into(),
            result: Ok(Disposition::Sent),
        });
        assert!(app.desk.update.checking.is_empty() && app.take_send_catch_up().is_none());
    }
    let (mut app, _feed) = chat("lead-a", ProjectHandler::Owner);
    enter(&mut app);
    let key = dispatch(&mut app);
    app.agents[1].project_authority.as_mut().unwrap().revision += 1;
    finish(&mut app, key, Ok(Disposition::Sent));
    assert!(app.desk.update.checking.is_empty() && app.take_send_catch_up().is_none());
}

#[test]
fn storage_alone_refusal_and_unknown_receipts_never_ack_or_replay() {
    for result in [
        Ok(Disposition::Queued),
        Err(OperationError::NotAttempted("offline".into())),
        Err(OperationError::Refused("private work still running".into())),
        Err(OperationError::Unconfirmed("disconnected".into())),
    ] {
        let (mut app, _feed) = chat("lead-a", ProjectHandler::Director);
        enter(&mut app);
        let key = dispatch(&mut app);
        let draft_kept = result.is_err();
        finish(&mut app, key, result);
        assert_eq!(!app.editor.text().is_empty(), draft_kept);
        assert!(app.desk.update.checking.is_empty());
        assert!(app.take_send_catch_up().is_none() && app.pending.is_none());
    }
}

#[test]
fn explicit_retry_has_a_new_cutoff_and_a_late_first_receipt_cannot_use_it() {
    let (mut app, _feed) = chat("lead-a", ProjectHandler::Owner);
    enter(&mut app);
    let first = dispatch(&mut app);
    finish(
        &mut app,
        first,
        Err(OperationError::Unconfirmed("lost".into())),
    );
    enter(&mut app);
    assert!(paint(&mut app, 120, 24).contains("r re-arm"));
    app.key(key(KeyCode::Char('r')));
    assert!(app.pending.is_none() && app.take_send_catch_up().is_none());
    app.agents[1].last_settled_turn.as_mut().unwrap().turn = 4;
    enter(&mut app);
    let retry = dispatch(&mut app);
    finish(&mut app, first, Ok(Disposition::Sent));
    assert!(app.take_send_catch_up().is_none());
    finish(&mut app, retry, Ok(Disposition::Sent));
    app.desk_updates_loaded("director".into(), Ok(vec![row("lead-a", "retry", 4)]));
    let params = checkpoint(&mut app);
    assert_eq!(params.observed[0].delivery_id, "retry".into());
    app.complete(Completion::CaughtUp(
        params,
        Err(OperationError::Unconfirmed("ack lost".into())),
    ));
    assert!(app.take_send_catch_up().is_none() && app.pending.is_none());
    assert!(app.editor.text().is_empty() && !app.chat_draft_is_unconfirmed());
}
