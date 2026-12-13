use super::*;
use crate::app::host::{DeskRead, DeskReadResult};
use crate::app::test_support::row;
use crate::app::{Link, Snapshot};
use crate::worker::{Completion, Receipt};
use crossterm::event::KeyModifiers;
use demi_protocol::daemon::Disposition;
use demi_protocol::ids::Timestamp;
use demi_protocol::topics::{
    ProjectTopic, ProjectUpdate, ProjectUpdatesParams, TopicExchange, TopicHistoryPage,
    TopicHistoryParams, TopicScope, TopicSendState,
};
use ratatui::{Terminal, backend::TestBackend};

fn populated() -> App {
    let mut director = row("director");
    director.role = Role::Director;
    let mut lead = row("lead-a");
    lead.parent_id = Some(director.id.clone());
    let mut other = row("lead-b");
    other.parent_id = Some(director.id.clone());
    let mut worker = row("worker");
    worker.parent_id = Some(lead.id.clone());
    let mut app = App::default();
    app.link.state = Link::Up;
    app.link.connected = true;
    app.complete(Completion::Snapshot(Ok(Snapshot {
        agents: vec![director, lead, other, worker],
        primary_director_id: Some("director".into()),
        ..Snapshot::default()
    })));
    app.selected = Some("director".into());
    app.sync_editor_agent();
    app.focus = Focus::Input;
    app
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::empty())
}

fn paint(app: &mut App, width: u16, height: u16) -> String {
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

fn topic(id: &str) -> ProjectTopic {
    ProjectTopic {
        id: id.into(),
        scope: TopicScope {
            director_id: "director".into(),
            lead_id: "lead-a".into(),
        },
        title: "Same title".into(),
    }
}

fn select_topic(app: &mut App, item: ProjectTopic) {
    app.desk_topics_loaded(item.scope.clone(), Ok(vec![item.clone()]));
    assert!(app.open_topic_link(&item.scope, &item.id));
}

#[test]
fn desk_highlight_and_worker_disclosure_never_retarget_the_composer() {
    for (width, height) in [(40, 22), (40, 40), (54, 28), (80, 24), (120, 24)] {
        let mut app = populated();
        app.paste("General draft");
        app.editor.handle_key(key(KeyCode::Left));
        let caret = app.editor.cursor_offset();
        app.project_new_loaded("director".into(), Ok(vec!["lead-a".into()]));
        app.open_project_desk();
        let text = paint(&mut app, width, height);
        assert!(
            text.contains("Project desk") && text.contains("New") && text.contains("Draft held"),
            "{width}×{height}: {text}"
        );
        assert!(
            !text.contains("worker   "),
            "folded workers should not be independent project rows"
        );
        app.key(key(KeyCode::Down));
        app.key(key(KeyCode::Right));
        let text = paint(&mut app, width, height);
        assert!(text.contains("└ worker"), "{text}");
        app.key(key(KeyCode::Enter));
        assert_eq!(app.desk.page(), Some(&Page::Overview("lead-a".into())));
        assert_eq!(app.selected, Some("director".into()));
        assert!(app.lead_has_new(&"director".into(), &"lead-a".into()));
        assert!(!matches!(app.project_work(), Some(Work::SeeLeadReplies(_))));
        app.key(key(KeyCode::Esc));
        app.key(key(KeyCode::Esc));
        assert_eq!(app.focus, Focus::Input);
        assert_eq!(app.editor.text(), "General draft");
        assert_eq!(app.editor.cursor_offset(), caret);
    }
}

#[test]
fn topic_never_offers_or_changes_the_directors_chat_presentation() {
    for focus in [Focus::Transcript, Focus::Input] {
        let mut app = populated();
        let item = topic("one");
        select_topic(&mut app, item.clone());
        // The underlying director chat is hydrated, but its transcript is hidden.
        app.transcript.agent = app.selected.clone();
        app.transcript.hydration = crate::app::Hydration::Ready(None);
        if focus == Focus::Input {
            app.key(key(KeyCode::Char('i')));
            app.paste("Topic draft");
            app.key(key(KeyCode::Esc));
        }
        assert_eq!(app.focus, focus);
        let caret = app.editor.cursor_offset();
        app.key(key(KeyCode::Char(' ')));
        let commands = paint(&mut app, 110, 28);
        assert!(commands.contains("Space · Leader"), "{commands}");
        assert!(!commands.contains("Show All") && !commands.contains("Show Quiet"));
        app.key(key(KeyCode::Char('v')));
        assert!(paint(&mut app, 110, 28).contains("No command for Space v"));
        assert!(!matches!(
            app.chat_work(),
            Some(Work::SetChatPresentation(_))
        ));
        assert_eq!(app.focus, focus);
        assert_eq!(app.topic_id(), Some(&item.id));
        if focus == Focus::Input {
            assert_eq!(app.editor.text(), "Topic draft");
            assert_eq!(app.editor.cursor_offset(), caret);
            assert!(app.editor.accepts_global_shortcuts());
        }
    }
}

#[test]
fn topic_drafts_stashes_and_receipts_keep_exact_identity() {
    let mut app = populated();
    let toggle = |app: &mut App| {
        for ch in [' ', 'c', 's'] {
            assert!(app.key(key(KeyCode::Char(ch))).is_none());
        }
    };
    app.paste("General draft");
    select_topic(&mut app, topic("one"));
    assert_eq!(app.selected, Some("director".into()));
    app.key(key(KeyCode::Char('i')));
    app.paste("Topic one draft");
    app.key(key(KeyCode::Esc));
    app.editor.handle_key(key(KeyCode::Left));
    let first_caret = app.editor.cursor_offset();
    toggle(&mut app);
    assert_eq!(app.editor.text(), "");
    assert!(app.has_current_stash());
    select_topic(&mut app, topic("two"));
    assert!(!app.has_current_stash());
    app.key(key(KeyCode::Char('i')));
    app.paste("Topic two draft");
    app.key(key(KeyCode::Enter));
    let Some(Work::Send(submission)) = app.pending.take() else {
        panic!("expected explicit Topic Send");
    };
    assert_eq!(submission.id, "director".into());
    assert_eq!(submission.topic.as_ref().unwrap().1, "two".into());
    let send = app.register_send(&submission);
    assert!(app.current_draft_send_pending());
    app.key(key(KeyCode::Esc));
    toggle(&mut app);
    assert!(!app.has_current_stash());
    assert_eq!(app.editor.text(), "Topic two draft");
    select_topic(&mut app, topic("one"));
    assert!(!app.current_draft_send_pending());
    toggle(&mut app);
    assert_eq!(app.editor.text(), "Topic one draft");
    assert_eq!(app.editor.cursor_offset(), first_caret);
    app.complete_receipt(Receipt::Sent {
        key: send,
        id: "director".into(),
        result: Ok(Disposition::Sent),
    });
    assert_eq!(app.editor.text(), "Topic one draft");
    select_topic(&mut app, topic("two"));
    assert_eq!(app.editor.text(), "");
    app.desk_open_chat("director".into());
    assert_eq!(app.editor.text(), "General draft");
}

#[test]
fn loss_of_topic_lead_disarms_same_director_fallback_and_keeps_both_drafts() {
    use demi_protocol::daemon::{IdParams, Notification};

    for lost_in_snapshot in [false, true] {
        let mut app = populated();
        app.paste("General draft must not send");
        let item = topic("topic-being-edited");
        select_topic(&mut app, item.clone());
        app.key(key(KeyCode::Char('i')));
        app.paste("Draft belonging to removed topic");
        assert_eq!(app.focus, Focus::Input);
        paint(&mut app, 40, 22);

        let lead = app
            .agents
            .iter()
            .find(|row| row.id == item.scope.lead_id)
            .unwrap()
            .clone();
        if lost_in_snapshot {
            let agents = app
                .agents
                .iter()
                .filter(|row| row.id != lead.id)
                .cloned()
                .collect();
            app.apply_snapshot(Ok(Snapshot {
                agents,
                primary_director_id: Some("director".into()),
                ..Snapshot::default()
            }));
        } else {
            app.notify(Notification::RowRemoved(IdParams {
                id: lead.id.clone(),
            }));
        }

        assert_eq!(app.focus, Focus::Transcript);
        assert!(app.bound_topic().is_none());
        assert_eq!(app.selected, Some("director".into()));
        assert_eq!(app.editor.text(), "General draft must not send");
        app.key(key(KeyCode::Enter));
        assert!(app.pending.is_none(), "Enter must not send General");
        // Recovery of the exact lead makes the original topic address valid
        // again. Reopen it explicitly to recover the independent draft.
        app.agents.push(lead);
        select_topic(&mut app, item);
        assert_eq!(app.editor.text(), "Draft belonging to removed topic");
        assert!(app.pending.is_none());
    }
}

#[test]
fn checkpoint_acknowledges_the_painted_cutoff_and_never_the_newer_result() {
    let mut app = populated();
    app.paste("Keep this draft");
    app.project_new_loaded("director".into(), Ok(vec!["lead-a".into()]));
    app.open_project_updates();
    let scope = topic("one").scope;
    let update = |id, turn| ProjectUpdate {
        scope: scope.clone(),
        latest: DeliveryId::from(id),
        turn,
        settled_at: Timestamp(turn.into()),
        checkpoint: None,
    };
    let load = |app: &mut App, row| {
        app.complete(Completion::DeskRead(
            DeskRead::Updates(ProjectUpdatesParams {
                director_id: "director".into(),
            }),
            Ok(DeskReadResult::Updates(vec![row])),
        ))
    };
    load(&mut app, update("first", 1));
    let text = paint(&mut app, 54, 28);
    assert!(
        text.contains("Progress · 1") && text.contains("ack visible"),
        "{text}"
    );
    app.key(key(KeyCode::Char('a')));
    let Some(Work::DeskWrite(DeskWrite::Acknowledge(params))) = app.pending.take() else {
        panic!("missing checkpoint acknowledgment");
    };
    assert_eq!(params.observed[0].delivery_id, "first".into());
    load(&mut app, update("second", 2));
    let receipts = params.observed.clone();
    app.complete(Completion::DeskWrite(
        DeskWrite::Acknowledge(params),
        Ok(DeskWriteResult::Acknowledged(receipts)),
    ));
    assert_eq!(app.desk_update_count(), Some(1));
    assert!(app.lead_has_new(&"director".into(), &"lead-a".into()));
    assert_eq!(app.editor.text(), "Keep this draft");

    // Acknowledge the newly painted cutoff; the empty state should fit the
    // phone without implying that Inbox or New was cleared.
    paint(&mut app, 40, 22);
    app.key(key(KeyCode::Char('a')));
    let Some(Work::DeskWrite(DeskWrite::Acknowledge(params))) = app.pending.take() else {
        panic!("missing second checkpoint acknowledgment");
    };
    assert_eq!(params.observed[0].delivery_id, "second".into());
    let receipts = params.observed.clone();
    app.complete(Completion::DeskWrite(
        DeskWrite::Acknowledge(params),
        Ok(DeskWriteResult::Acknowledged(receipts)),
    ));
    let text = paint(&mut app, 40, 22);
    assert!(
        text.contains("No new progress or pending decisions."),
        "{text}"
    );
    assert!(app.lead_has_new(&"director".into(), &"lead-a".into()));
}

#[test]
fn director_invalidation_refreshes_another_clients_open_updates() {
    let mut client_a = populated();
    let mut client_b = populated();
    for client in [&mut client_a, &mut client_b] {
        client.open_project_updates();
        assert!(matches!(
            client.desk_update_work(),
            Some(Work::DeskRead(DeskRead::Updates(_)))
        ));
        assert!(client.desk_update_work().is_none());
        assert_eq!(client.desk.page(), Some(&Page::Updates));
    }
    // The daemon publishes the identical director row when only its durable
    // checkpoint changes. Neither client needs to leave Updates or poll.
    let unchanged = client_b
        .agents
        .iter()
        .find(|row| row.role == Role::Director)
        .unwrap()
        .clone();
    client_b.notify(demi_protocol::daemon::Notification::Row(unchanged));
    assert!(
        matches!(client_b.desk_update_work(), Some(Work::DeskRead(DeskRead::Updates(params))) if params.director_id == "director".into())
    );
    assert!(client_a.desk_update_work().is_none());
}

#[test]
fn only_exact_history_receipt_recovers_uncertain_topic_draft_without_consuming_edits() {
    let mut app = populated();
    let discussion = topic("one");
    select_topic(&mut app, discussion.clone());
    app.key(key(KeyCode::Char('i')));
    app.paste("Possibly sent");
    app.key(key(KeyCode::Enter));
    let Some(Work::Send(submission)) = app.pending.take() else {
        panic!("topic send absent");
    };
    let op = submission.topic.as_ref().unwrap().2.clone();
    let receipt = app.register_send(&submission);
    app.complete_receipt(Receipt::Sent {
        key: receipt,
        id: "director".into(),
        result: Err(OperationError::Unconfirmed("link lost".into())),
    });
    app.key(key(KeyCode::Enter));
    assert!(app.pending.is_none());
    let result = |app: &mut App, operation_id| {
        app.desk_topic_history_loaded(
            TopicHistoryParams {
                scope: discussion.scope.clone(),
                topic_id: discussion.id.clone(),
                before: None,
            },
            Ok(TopicHistoryPage {
                exchanges: vec![TopicExchange {
                    operation_id,
                    submitted_at: Timestamp(1),
                    text: "Possibly sent".into(),
                    state: TopicSendState::Accepted {
                        disposition: Disposition::Sent,
                    },
                    opening: None,
                    reply: None,
                }],
                older_before: None,
            }),
        )
    };
    // Same text with a different operation is not evidence.
    result(&mut app, "other operation".into());
    app.key(key(KeyCode::Enter));
    assert!(app.pending.is_none());
    app.paste("; newly edited");
    result(&mut app, op);
    assert!(!app.editor.text().is_empty());
    let edited = app.editor.text();
    app.key(key(KeyCode::Enter));
    let Some(Work::Send(next)) = app.pending.take() else {
        panic!("newer draft was blocked");
    };
    assert_eq!(next.text, edited);
}

#[test]
fn late_topic_creation_does_not_open_over_a_revisited_subject_form() {
    let mut app = populated();
    app.open_project_desk();
    app.open_project_overview("lead-a".into());
    app.new_project_topic();
    app.paste("First subject");
    app.key(key(KeyCode::Enter));
    let Some(Work::DeskWrite(DeskWrite::Create(params))) = app.pending.take() else {
        panic!("missing create");
    };
    app.key(key(KeyCode::Esc));
    app.new_project_topic();
    app.paste("Different subject");
    app.complete(Completion::DeskWrite(
        DeskWrite::Create(params.clone()),
        Ok(DeskWriteResult::Created(ProjectTopic {
            id: "original".into(),
            title: params.title,
            scope: params.scope,
        })),
    ));
    assert!(app.desk_topic_entry_active());
    assert!(app.topic_id().is_none());
    assert!(paint(&mut app, 40, 22).contains("Different subject"));
}

#[test]
fn a_painted_click_does_not_retarget_when_the_row_disappears() {
    let mut app = populated();
    app.open_project_desk();
    app.desk.select(Some(RowId::Lead("lead-a".into())));
    paint(&mut app, 54, 28);
    let area = app
        .desk
        .hits
        .iter()
        .find(|hit| hit.action == Action::Row(RowId::Lead("lead-a".into())))
        .unwrap()
        .area;
    let button = MouseButton::Left;
    app.mouse(MouseEventKind::Down(button), area.x, area.y);
    app.agents.retain(|row| row.id != "lead-a".into());
    app.mouse(MouseEventKind::Up(button), area.x, area.y);
    assert_eq!(app.desk.page(), Some(&Page::Projects));
    assert_eq!(app.selected, Some("director".into()));
    assert!(app.pending.is_none());
}

fn authority(app: &mut App, handler: ProjectHandler, revision: u64) {
    app.direct.supported = true;
    app.direct.fresh = true;
    for member in app
        .agents
        .iter_mut()
        .filter(|row| ["lead-a", "worker"].contains(&row.id.0.as_str()))
    {
        member.project_authority = Some(ProjectAuthority {
            lead_id: "lead-a".into(),
            director_id: "director".into(),
            handler,
            revision,
        });
    }
}

#[test]
fn project_rows_show_question_and_lifecycle_without_treating_draft_or_new_as_global() {
    use demi_protocol::agent::{Lifecycle, StopReason};
    let question = "Keep both headers for one release?";
    let mut app = populated();
    authority(&mut app, ProjectHandler::Director, 0);
    app.agents
        .iter_mut()
        .find(|a| a.id.0 == "lead-b")
        .unwrap()
        .lifecycle = Lifecycle::Stopped(StopReason::User);
    app.inbox.requests = vec![serde_json::from_value(serde_json::json!({
        "id":"exact-question", "agentId":"worker", "createdAt":1, "nativeId":"private-native",
        "body":{"kind":"elicitation","request":{"mode":"form","sessionId":"s","message":question,
            "requestedSchema":{"type":"object","properties":{"answer":{"type":"boolean"}}},
            "_meta":{"secret":"not-a-desk-preview"}}}
    })).unwrap()];
    app.paste("separate General draft");
    app.project_new_loaded("director".into(), Ok(vec!["lead-b".into()]));
    app.open_project_desk();
    app.desk.select(Some(RowId::Lead("lead-a".into())));
    for (width, height) in [(40, 22), (40, 40), (54, 28), (80, 24), (120, 24)] {
        let view = paint(&mut app, width, height);
        for phrase in [
            question,
            "director handling",
            "Draft held · General",
            "▸ lead-a",
            "Inbox",
        ] {
            assert!(view.contains(phrase), "{width}×{height}: {phrase}: {view}");
        }
        assert!(!view.contains("private-native") && !view.contains("not-a-desk-preview"));
        assert!(!view.contains("New · Proj") && !view.contains("New · lead-a"));
    }
    assert_eq!(app.desk_label(&"lead-b".into()).unwrap().1, "stopped");
    app.key(key(KeyCode::Enter));
    let view = paint(&mut app, 54, 28);
    assert!(
        view.contains("Discuss with director") && view.contains("lead-a · lead chat"),
        "{view}"
    );
    assert!(view.contains(question) && !view.contains("New · lead-a"));
    assert_eq!(
        app.desk.selected(),
        Some(&RowId::Decision("exact-question".into()))
    );
    app.key(key(KeyCode::Enter));
    app.key(key(KeyCode::Enter));
    assert_eq!(app.inbox_detail_id(), Some(&"exact-question".into()));
    assert!(app.pending.is_none());
}

#[test]
fn desk_handoff_pointer_intent_is_invalid_after_revision_change_or_resize() {
    let mut app = populated();
    authority(&mut app, ProjectHandler::Director, 0);
    app.open_project_desk();
    app.open_project_overview("lead-a".into());
    paint(&mut app, 54, 28);
    let target = app
        .desk
        .hits
        .iter()
        .find(|hit| matches!(hit.action, Action::Handoff(_, HandoffAction::Take(_))))
        .unwrap()
        .area;
    let left = MouseButton::Left;
    app.mouse(MouseEventKind::Down(left), target.x, target.y);
    authority(&mut app, ProjectHandler::Owner, 1);
    app.mouse(MouseEventKind::Up(left), target.x, target.y);
    assert!(!app.direct_has_dialog());
    paint(&mut app, 54, 28);
    app.mouse(MouseEventKind::Down(left), target.x, target.y);
    app.terminal_resized();
    paint(&mut app, 54, 28);
    app.mouse(MouseEventKind::Up(left), target.x, target.y);
    assert!(!app.direct_has_dialog());
    app.mouse(MouseEventKind::Down(left), target.x, target.y);
    app.mouse(MouseEventKind::Up(left), target.x, target.y);
    assert!(
        app.direct_has_dialog(),
        "fresh verified gesture still opens review"
    );
    assert!(app.pending.is_none(), "review is not a mutation");
}
