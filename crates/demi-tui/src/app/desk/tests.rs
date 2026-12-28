use super::*;
use crate::app::host::{DeskRead, DeskReadResult};
use crate::app::test_support::row;
use crate::app::{Link, Snapshot, sync::CommandLane};
use crate::worker::{Completion, Receipt};
use crossterm::event::KeyModifiers;
use demi_protocol::daemon::Disposition;
use demi_protocol::ids::Timestamp;
use demi_protocol::topics::{
    AckUpdatesParams, ProjectTopic, ProjectUpdate, ProjectUpdatesParams, TopicExchange,
    TopicHistoryPage, TopicHistoryParams, TopicScope, TopicSendState,
};
use ratatui::{Terminal, backend::TestBackend};

pub(super) fn populated() -> App {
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

pub(super) fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::empty())
}

pub(super) fn paint(app: &mut App, width: u16, height: u16) -> String {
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

fn paint_excerpt(app: &mut App, lead: &str, id: &str, width: u16, height: u16) -> (String, bool) {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    let mut painted = false;
    terminal
        .draw(|frame| {
            painted = app.draw_desk_report(frame, frame.area(), &lead.into(), &id.into());
        })
        .unwrap();
    let buffer = terminal.backend().buffer();
    let text = (0..height)
        .map(|y| {
            (0..width)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    (text, painted)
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
        load_updates(&mut app, vec![report("lead-a", "latest", 3)]);
        app.open_project_desk();
        let text = paint(&mut app, width, height);
        assert!(
            text.contains("Project desk")
                && !text.contains("Draft held · General")
                && !text.contains("General draft")
                && text
                    .lines()
                    .filter(|line| line.trim_end().ends_with(" Update"))
                    .count()
                    == 1
                && !text.lines().any(|line| line.trim_end().ends_with(" New")),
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
        assert_eq!(app.desk_update_count(), Some(1));
        assert!(
            app.pending.is_none(),
            "navigation cannot acknowledge a report"
        );
        app.key(key(KeyCode::Esc));
        app.key(key(KeyCode::Esc));
        assert_eq!(app.focus, Focus::Input);
        assert_eq!(app.editor.text(), "General draft");
        assert_eq!(app.editor.cursor_offset(), caret);
    }
}

#[test]
fn desk_branch_arrows_accept_repeat_without_a_prior_press() {
    let mut app = populated();
    app.open_project_desk();
    app.key(key(KeyCode::Down));
    let folded = paint(&mut app, 54, 28);
    assert!(folded.contains("› ▸ lead-a"), "{folded}");

    let repeat = |code| KeyEvent::new_with_kind(code, KeyModifiers::NONE, KeyEventKind::Repeat);
    app.key(repeat(KeyCode::Right));
    let expanded = paint(&mut app, 54, 28);
    assert!(
        expanded.contains("› ▾ lead-a") && expanded.contains("└ worker"),
        "{expanded}"
    );
    app.key(repeat(KeyCode::Right));
    app.key(repeat(KeyCode::Enter));
    assert_eq!(paint(&mut app, 54, 28), expanded);

    app.key(key(KeyCode::Down));
    assert_eq!(app.desk.selected(), Some(&RowId::Chat("worker".into())));
    for _ in 0..2 {
        app.key(repeat(KeyCode::Left));
        assert_eq!(paint(&mut app, 54, 28), folded);
    }
    for (modifiers, kind) in [
        (KeyModifiers::NONE, KeyEventKind::Release),
        (KeyModifiers::SHIFT, KeyEventKind::Repeat),
    ] {
        app.key(KeyEvent::new_with_kind(KeyCode::Right, modifiers, kind));
        assert_eq!(paint(&mut app, 54, 28), folded);
    }

    app.key(key(KeyCode::Enter));
    assert_eq!(app.desk.page(), Some(&Page::Overview("lead-a".into())));
    app.key(repeat(KeyCode::Right));
    app.key(key(KeyCode::Esc));
    assert_eq!(paint(&mut app, 54, 28), folded);
    assert_eq!(app.selected, Some("director".into()));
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

pub(super) fn attach_in_general(
    app: &mut App,
) -> (
    std::sync::mpsc::Sender<crate::worker::Feed>,
    crate::app::attachments::AttachmentTarget,
) {
    let (feed, rx) = std::sync::mpsc::channel();
    app.link.feed = Some(rx);
    app.apply_attachment_generation(Some("cache-1".into()));
    let director = app
        .agents
        .iter_mut()
        .find(|row| row.id.0 == "director")
        .unwrap();
    director.attachment_writer = Some(1);
    director.conversation = Some(demi_protocol::conversation::Conversation {
        generation: 0,
        first_launch: 1,
        launch: 1,
        turn: 0,
    });
    app.focus = Focus::Input;
    let target = app.attachment_import_target().unwrap();
    assert!(app.append_attachment_refs(
        &target,
        vec![demi_protocol::attachment::AttachmentRef {
            id: "file-id".into(),
            name: "general-only.png".into(),
            bytes: 42,
        }]
    ));
    (feed, target)
}

#[test]
fn desk_and_overview_count_file_only_drafts_for_the_exact_chat() {
    let mut app = populated();
    authority(&mut app, ProjectHandler::Owner, 1);
    let (feed, rx) = std::sync::mpsc::channel();
    app.link.feed = Some(rx);
    app.apply_attachment_generation(Some("cache-1".into()));
    for row in &mut app.agents {
        row.attachment_writer = Some(1);
    }
    let id = AgentId::from("worker");
    app.desk_open_chat(id.clone());
    app.focus = Focus::Input;
    paint(&mut app, 54, 28);
    let target = app.attachment_import_target().unwrap();
    assert!(app.append_attachment_refs(
        &target,
        vec![demi_protocol::attachment::AttachmentRef {
            id: "opaque".into(),
            name: "private.png".into(),
            bytes: 42,
        }]
    ));
    assert!(app.editor.text().is_empty());
    app.desk_open_chat("director".into());
    app.open_project_desk();
    assert!(app.desk_chat_draft_present(&id));
    for other in ["director", "lead-a", "lead-b"] {
        assert!(!app.desk_chat_draft_present(&other.into()));
    }
    app.open_project_overview("lead-a".into());
    app.desk.select(Some(RowId::Chat(id)));
    for (cols, rows) in [(40, 22), (54, 28), (120, 24)] {
        let view = paint(&mut app, cols, rows);
        assert!(
            view.contains("Draft held") && !view.contains("private.png"),
            "{view}"
        );
    }
    drop(feed);
}

#[test]
fn project_topic_never_displays_or_submits_the_directors_general_files() {
    let mut app = populated();
    let (_feed, general) = attach_in_general(&mut app);
    select_topic(&mut app, topic("independent"));
    app.key(key(KeyCode::Char('i')));
    assert!(app.current_attachment_refs().is_empty());
    assert!(app.attachment_import_target().is_none());
    assert!(!paint(&mut app, 54, 28).contains("general-only.png"));
    app.paste("For the topic only");
    app.key(key(KeyCode::Enter));
    let Some(Work::Send(send)) = app.pending.take() else {
        panic!("topic send blocked by unrelated General files")
    };
    assert!(send.topic.is_some() && send.attachments.is_none());
    app.desk_open_chat("director".into());
    app.key(key(KeyCode::Char('i')));
    assert_eq!(app.current_attachment_refs().len(), 1);
    assert!(!app.attachment_target_is_current(&general));
    assert_eq!(app.attachment_import_target().unwrap().draft, general.draft);
}

#[test]
fn choosing_the_current_director_opens_general_from_a_topic_or_its_desk() {
    for from_desk in [false, true] {
        let mut app = populated();
        app.paste("General draft");
        let item = topic("one");
        select_topic(&mut app, item.clone());
        app.key(key(KeyCode::Char('i')));
        app.paste("Topic draft");
        app.key(key(KeyCode::Esc));
        if from_desk {
            app.open_project_desk();
            assert!(app.desk_is_open());
        }
        for ch in [' ', 'g'] {
            app.key(key(KeyCode::Char(ch)));
        }
        let view = paint(&mut app, 54, 28);
        let (y, line) = view
            .lines()
            .enumerate()
            .find(|(_, line)| line.contains("› director"))
            .expect("the current director is a selectable row");
        if from_desk {
            let x = line[..line.find("director").unwrap()].width();
            app.mouse(MouseEventKind::Down(MouseButton::Left), x as u16, y as u16);
        } else {
            app.key(key(KeyCode::Enter));
        }
        assert!(!app.desk_is_open());
        assert!(app.topic_id().is_none());
        assert_eq!(app.focus, Focus::Transcript);
        assert_eq!(app.editor_agent, Some("director".into()));
        assert_eq!(app.editor.text(), "General draft");
        assert!(app.pending.is_none());

        select_topic(&mut app, item.clone());
        assert_eq!(app.topic_id(), Some(&item.id));
        assert_eq!(app.editor.text(), "Topic draft");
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
fn topic_runs_controls_on_its_named_director_and_never_spends_a_general_draft() {
    use demi_protocol::control::{AgentCommand, CommandAction, CommandSource};
    use demi_protocol::panel::{PanelCall, PanelOp};

    let mut app = populated();
    app.editor.set_text("General draft, same revision");
    let item = topic("native-topic-controls");
    select_topic(&mut app, item.clone());
    app.focus_input();
    let director = item.scope.director_id.clone();
    app.complete(Completion::Commands {
        id: director.clone(),
        result: Ok(vec![AgentCommand {
            name: "compact".into(),
            description: None,
            source: CommandSource::Builtin,
            action: CommandAction::Compact,
        }]),
    });
    app.editor.set_text("/comp");
    let view = paint(&mut app, 54, 28);
    assert!(
        view.contains("director · Commands") && view.contains("/compact"),
        "{view}"
    );
    app.key(key(KeyCode::Enter));
    assert!(matches!(app.pending.take(), Some(Work::Compact { id, .. }) if id == director));
    assert!(app.editor.text().is_empty());
    assert_eq!(app.topic_id(), Some(&item.id));

    app.editor.set_text("/mcp");
    app.key(key(KeyCode::Enter));
    let view = paint(&mut app, 54, 28);
    assert!(view.contains("/mcp · director"), "{view}");
    assert!(matches!(
        app.panel_work(),
        Some(Work::Panel { call: PanelCall { agent_id, op: PanelOp::Catalog }, .. })
            if agent_id == director
    ));
    assert!(app.pending.is_none());
    assert_eq!(app.topic_id(), Some(&item.id));
    assert_eq!(app.editor.text(), "/mcp");
    app.dismiss_panel();
    app.desk_open_chat(director);
    assert_eq!(app.editor.text(), "General draft, same revision");
}

#[test]
fn topic_thinking_picker_filters_for_its_director_without_touching_general() {
    use demi_protocol::control::{AgentCommand, CommandAction, CommandSource, ModelsResult};

    let mut app = populated();
    app.editor.set_text("Unrelated General draft");
    let item = topic("thinking");
    let director = item.scope.director_id.clone();
    select_topic(&mut app, item.clone());
    app.focus_input();
    app.complete(Completion::Commands {
        id: director.clone(),
        result: Ok(vec![AgentCommand {
            name: "thinking".into(),
            description: None,
            source: CommandSource::Builtin,
            action: CommandAction::Thinking,
        }]),
    });
    app.paste("/thinking");
    app.key(key(KeyCode::Enter));
    let Some(Work::Models {
        id,
        kind,
        revision,
        cycle,
    }) = app.pending.take()
    else {
        panic!("expected topic picker");
    };
    app.complete(Completion::Models {
        id,
        kind,
        revision,
        cycle,
        result: Ok(ModelsResult {
            thinking_levels: vec!["minimal".into(), "high".into()],
            ..Default::default()
        }),
    });
    app.key(key(KeyCode::Char('h')));
    let view = paint(&mut app, 54, 28);
    assert!(
        view.contains("director · Choose thinking") && view.contains("› high"),
        "{view}"
    );
    app.key(key(KeyCode::Enter));
    assert!(matches!(app.pending.take(), Some(Work::Configure {
        id, model: None, thinking: Some(level), ..
    }) if id == director && level == "high"));
    assert_eq!(app.topic_id(), Some(&item.id));
    assert!(app.editor.text().is_empty());
    app.desk_open_chat(director);
    assert_eq!(app.editor.text(), "Unrelated General draft");
}

#[test]
fn topic_refuses_prompt_commands_and_general_rotation_without_any_send() {
    use demi_protocol::control::{AgentCommand, CommandAction, CommandSource};

    for use_v2 in [false, true] {
        let mut app = populated();
        if use_v2 {
            app.set_director_topics_available(true);
            app.open_project_desk();
            app.open_project_overview("lead-a".into());
            app.new_project_topic();
        } else {
            select_topic(&mut app, topic("prompt-like-command"));
        }
        app.focus_input();
        let topic_id = app.topic_id().cloned().unwrap();
        app.fresh.available = true;
        app.complete(Completion::Commands {
            id: "director".into(),
            result: Ok(vec![AgentCommand {
                name: "fixture-prompt".into(),
                description: None,
                source: CommandSource::Extension,
                action: CommandAction::Prompt,
            }]),
        });
        for (text, expected) in [
            (
                "/fixture-prompt arguments",
                "cannot be attributed to this topic on director",
            ),
            ("/new", "only available in owner General"),
            ("/fixture/reference.txt", "use @path"),
        ] {
            app.editor.set_text(text);
            app.key(key(KeyCode::Enter));
            assert!(
                app.notice_text().contains(expected),
                "{}",
                app.notice_text()
            );
            assert!(app.pending.is_none() && !app.panels.active());
            assert_eq!(app.topic_id(), Some(&topic_id));
            assert_eq!(app.editor.text(), text);
        }
    }
}

#[test]
fn an_absolute_at_reference_is_topic_text_not_a_slash_command() {
    let mut app = populated();
    let item = topic("reference-topic");
    select_topic(&mut app, item.clone());
    app.focus_input();
    app.editor.set_text("@/fixture/reference.txt ");
    app.key(key(KeyCode::Enter));
    let Some(Work::Send(send)) = app.pending.take() else {
        panic!("expected a topic send, not a control");
    };
    assert_eq!(send.id, item.scope.director_id);
    assert_eq!(send.topic.unwrap().1, item.id);
    assert_eq!(send.text, "@/fixture/reference.txt ");
}

#[test]
fn a_deferred_topic_command_cannot_run_from_another_topic_or_general() {
    use demi_protocol::control::{AgentCommand, CommandAction, CommandSource};

    let mut app = populated();
    app.editor.set_text("/compact");
    select_topic(&mut app, topic("previous"));
    app.focus_input();
    app.editor.set_text("/compact");
    app.key(key(KeyCode::Enter));
    assert!(app.popup.deferred_slash.is_some());
    select_topic(&mut app, topic("next"));
    app.desk_open_chat("director".into());
    app.complete(Completion::Commands {
        id: "director".into(),
        result: Ok(vec![AgentCommand {
            name: "compact".into(),
            description: None,
            source: CommandSource::Builtin,
            action: CommandAction::Compact,
        }]),
    });
    assert!(app.pending.is_none());
    assert_eq!(app.editor.text(), "/compact");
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

fn report(lead: &str, id: &str, turn: u32) -> ProjectUpdate {
    ProjectUpdate {
        scope: TopicScope {
            director_id: "director".into(),
            lead_id: lead.into(),
        },
        latest: id.into(),
        turn,
        settled_at: Timestamp(turn.into()),
        checkpoint: None,
    }
}

fn load_updates(app: &mut App, rows: Vec<ProjectUpdate>) {
    app.complete(Completion::DeskRead(
        DeskRead::Updates(ProjectUpdatesParams {
            director_id: "director".into(),
        }),
        Ok(DeskReadResult::Updates(rows)),
    ));
}

fn take_ack(app: &mut App) -> AckUpdatesParams {
    let Some(Work::DeskWrite(DeskWrite::Acknowledge(params))) = app.pending.take() else {
        panic!("missing report acknowledgment");
    };
    assert_eq!(
        params.observed.len(),
        1,
        "one exact report per acknowledgment"
    );
    app.command_lane = CommandLane::Owner;
    params
}

fn release_ack(app: &mut App, code: KeyCode) {
    app.key(KeyEvent::new_with_kind(
        code,
        KeyModifiers::empty(),
        KeyEventKind::Release,
    ));
}

fn confirm_ack(app: &mut App, params: AckUpdatesParams) {
    app.command_lane = CommandLane::Idle;
    let receipts = params.observed.clone();
    app.complete(Completion::DeskWrite(
        DeskWrite::Acknowledge(params),
        Ok(DeskWriteResult::Acknowledged(receipts)),
    ));
}

fn update_id(lead: &str, id: &str) -> RowId {
    RowId::Report(lead.into(), id.into())
}

fn decision(app: &mut App) {
    app.inbox.requests.push(serde_json::from_value(serde_json::json!({
        "id":"request", "agentId":"worker", "createdAt":1, "nativeId":"native-request",
        "body":{"kind":"elicitation","request":{"mode":"form","sessionId":"s","message":"Approve this?",
            "requestedSchema":{"type":"object","properties":{"answer":{"type":"boolean"}}}}}
    })).unwrap());
}

fn load_excerpt(app: &mut App, lead: &str, id: &str) {
    load_excerpt_text(app, lead, id, "First line of the exact reply\nSecond line");
}

fn load_excerpt_text(app: &mut App, lead: &str, id: &str, text: &str) {
    load_excerpt_truncated(app, lead, id, text, false);
}

fn load_excerpt_truncated(app: &mut App, lead: &str, id: &str, text: &str, truncated: bool) {
    use demi_protocol::project::{LeadRepliesParams, LeadReplyHistoryPage};
    app.desk_excerpt_loaded(
        LeadRepliesParams {
            root_id: "director".into(),
            lead_id: lead.into(),
            before: None,
        },
        id.into(),
        Ok(
            serde_json::from_value::<LeadReplyHistoryPage>(serde_json::json!({
                "replies":[{"id":id, "seen":false, "result":{
                    "id":lead, "name":lead, "turn":1, "settledAt":1, "status":"done",
                    "text":text, "truncated":truncated
                }}]
            }))
            .unwrap(),
        ),
    );
}

#[test]
fn updates_acknowledges_the_painted_cutoff_and_never_the_newer_result() {
    let mut app = populated();
    app.paste("Keep this draft");
    app.open_project_updates();
    load_updates(&mut app, vec![report("lead-a", "first", 1)]);
    load_excerpt(&mut app, "lead-a", "first");
    paint(&mut app, 54, 28);
    app.key(key(KeyCode::Enter));
    assert!(paint(&mut app, 54, 28).contains("a acknowledge"));
    app.key(key(KeyCode::Char('a')));
    let params = take_ack(&mut app);
    assert_eq!(params.observed[0].delivery_id, "first".into());
    load_updates(&mut app, vec![report("lead-a", "second", 2)]);
    confirm_ack(&mut app, params);
    assert_eq!(app.desk.selected(), Some(&update_id("lead-a", "second")));
    assert_eq!(app.desk_update_count(), Some(1));
    assert_eq!(
        app.desk_latest_update(&"lead-a".into()).as_deref(),
        Some("Report · turn 2")
    );
    assert_eq!(app.editor.text(), "Keep this draft");

    // Open the next exact report; a list preview does not arm acknowledgment.
    release_ack(&mut app, KeyCode::Char('a'));
    load_excerpt(&mut app, "lead-a", "second");
    paint(&mut app, 40, 22);
    app.key(key(KeyCode::Enter));
    paint(&mut app, 40, 22);
    app.key(key(KeyCode::Char('a')));
    let params = take_ack(&mut app);
    assert_eq!(params.observed[0].delivery_id, "second".into());
    confirm_ack(&mut app, params);
    let text = paint(&mut app, 40, 22);
    assert!(text.contains("No new reports."), "{text}");
    assert_eq!(app.desk_update_count(), Some(0));
    app.key(key(KeyCode::Esc));
    let text = paint(&mut app, 80, 24);
    assert!(
        !text.contains("Updates 1") && !text.contains("Upd 1"),
        "{text}"
    );
    app.open_project_desk();
    let text = paint(&mut app, 40, 22);
    assert!(
        !text
            .lines()
            .any(|line| line.trim_end().ends_with(" Update")),
        "{text}"
    );
}

#[test]
fn project_desk_keeps_updates_badge_and_space_route_without_footer_action() {
    let mut app = populated();
    app.open_project_desk();
    load_updates(&mut app, vec![report("lead-a", "latest", 1)]);
    let view = paint(&mut app, 54, 28);
    assert_eq!(app.desk_update_count(), Some(1));
    assert!(view.contains("Updates 1"), "{view}");
    let footer = view
        .lines()
        .nth(usize::from(app.desk.pane.bottom() - 1))
        .unwrap();
    assert!(!footer.contains("Updates"), "{footer}");
    app.key(key(KeyCode::Char(' ')));
    app.key(key(KeyCode::Char('u')));
    assert_eq!(app.desk.page(), Some(&Page::Updates));
}

#[test]
fn updates_list_contains_reports_only_and_never_acknowledges_previews() {
    let mut app = populated();
    decision(&mut app);
    let updates = vec![report("lead-a", "first", 2), report("lead-b", "last", 1)];
    let a = key(KeyCode::Char('a'));
    app.open_project_updates();
    load_updates(&mut app, updates);
    load_excerpt(&mut app, "lead-a", "first");
    for (width, height) in [(120, 24), (54, 28), (40, 22)] {
        let text = paint(&mut app, width, height);
        for unexpected in [
            "Needs you",
            "Progress",
            "Project activity",
            "Approve this?",
            "a ack",
            "b ack",
        ] {
            assert!(!text.contains(unexpected), "{unexpected}: {text}");
        }
        assert!(text.contains("Turn 2") && text.contains("Turn 1"), "{text}");
        assert_eq!(app.desk_update_count(), Some(2));
        app.key(a);
        app.key(key(KeyCode::Char('b')));
        assert!(app.pending.is_none());
    }
    app.key(key(KeyCode::Char('?')));
    let help = paint(&mut app, 54, 28);
    assert!(
        help.contains("Open report excerpt") && !help.contains("Ack"),
        "{help}"
    );
    app.key(key(KeyCode::Esc));
    assert_eq!(app.inbox.requests.len(), 1);
}

#[test]
fn updates_detail_ack_targets_the_open_excerpt_and_advances_until_list() {
    let mut app = populated();
    app.open_project_updates();
    let atlas = report("lead-a", "old", 2);
    let beacon = report("lead-b", "last", 1);
    load_updates(&mut app, vec![atlas, beacon.clone()]);
    paint(&mut app, 54, 28);
    app.key(key(KeyCode::Enter));
    let a = key(KeyCode::Char('a'));
    paint(&mut app, 54, 28);
    app.key(a);
    assert!(
        app.pending.is_none(),
        "loading placeholder isn't an excerpt"
    );
    load_excerpt(&mut app, "lead-a", "old");
    load_excerpt(&mut app, "lead-b", "last");
    let newer = report("lead-a", "new", 3);
    load_updates(&mut app, vec![newer, beacon]);
    let text = paint(&mut app, 54, 28);
    assert!(
        text.contains("a acknowledge") && !text.contains("b ack"),
        "{text}"
    );
    app.key(key(KeyCode::Down));
    app.key(a);
    assert!(app.pending.is_none(), "detail moved after paint");
    paint(&mut app, 54, 28);
    for kind in [KeyEventKind::Release, KeyEventKind::Repeat] {
        app.key(KeyEvent::new_with_kind(a.code, KeyModifiers::empty(), kind));
        assert!(app.pending.is_none());
    }
    app.key(a);
    let params = take_ack(&mut app);
    assert_eq!(params.observed[0].delivery_id, "old".into());
    assert_eq!(
        app.desk.page(),
        Some(&Page::Report("lead-a".into(), "old".into()))
    );
    confirm_ack(&mut app, params);
    assert_eq!(
        app.desk.page(),
        Some(&Page::Report("lead-b".into(), "last".into()))
    );
    assert_eq!(app.desk.pages.len(), 2);
    release_ack(&mut app, a.code);
    paint(&mut app, 54, 28);
    app.key(a);
    let params = take_ack(&mut app);
    assert_eq!(params.observed[0].delivery_id, "last".into());
    confirm_ack(&mut app, params);
    assert_eq!(app.desk.page(), Some(&Page::Updates));
    assert_eq!(app.desk.selected(), Some(&update_id("lead-a", "new")));
}

#[test]
fn updates_excerpt_renders_chat_markdown_and_reflows_at_phone_widths() {
    let source = "# Reply\n\n**Bold** with *care*, `inline`, and [link](https://example.test).\n\n```text\n  first\n\n  last \u{1b}[31m&#x1b;[32m\n```";
    for (width, height) in [(54, 28), (40, 22)] {
        let mut app = populated();
        app.open_project_updates();
        load_updates(&mut app, vec![report("lead-a", "styled", 1)]);
        load_excerpt_text(&mut app, "lead-a", "styled", source);
        paint(&mut app, width, height);
        app.key(key(KeyCode::Enter));
        assert_eq!(
            app.desk.page(),
            Some(&Page::Report("lead-a".into(), "styled".into()))
        );
        let text = paint(&mut app, width, height);
        assert!(
            text.contains("Reply") && !text.contains("# Reply"),
            "{width}×{height}: {text}"
        );
        assert!(
            text.contains("Bold") && !text.contains("**Bold**"),
            "{width}×{height}: {text}"
        );
        assert!(
            text.contains("first") && text.contains("last"),
            "{width}×{height}: {text}"
        );
        assert!(
            !text.contains('\u{1b}'),
            "terminal controls escaped: {text:?}"
        );
        app.key(key(KeyCode::Char('?')));
        let help = paint(&mut app, width, height);
        assert!(help.contains("Acknowledge if shown"), "{help}");
    }
}

#[test]
fn updates_empty_and_syntax_only_markdown_explains_absence_and_cannot_ack() {
    for (source, truncated) in [
        ("", false),
        ("   \n\n", false),
        ("[unused]: https://example.test", false),
        ("[unused]: https://example.test", true),
        ("&#160;&#8203;", false),
        ("\u{2800}", false),
        ("**&#10240;**", false),
    ] {
        let mut app = populated();
        app.open_project_updates();
        load_updates(&mut app, vec![report("lead-a", "empty", 1)]);
        load_excerpt_truncated(&mut app, "lead-a", "empty", source, truncated);
        paint(&mut app, 40, 22);
        app.key(key(KeyCode::Enter));
        let text = paint(&mut app, 40, 22);
        assert!(text.contains("No visible excerpt"), "{text}");
        assert_eq!(text.contains("[Report excerpt truncated]"), truncated);
        assert!(!text.contains("a ack"), "{text}");
        app.key(key(KeyCode::Char('?')));
        let help = paint(&mut app, 40, 22);
        assert!(
            help.contains("Report excerpt") && !help.contains("Ack"),
            "{help}"
        );
        app.key(key(KeyCode::Esc));
        paint(&mut app, 40, 22);
        app.key(key(KeyCode::Char('a')));
        assert!(
            app.pending.is_none(),
            "empty excerpt was acknowledged: {source:?}"
        );
    }
}

#[test]
fn updates_truncated_footer_is_outside_unclosed_markdown_and_not_ackable_alone() {
    let mut app = populated();
    app.open_project_updates();
    load_updates(&mut app, vec![report("lead-a", "truncated", 1)]);
    load_excerpt_truncated(
        &mut app,
        "lead-a",
        "truncated",
        "```text\nVisible **source**",
        true,
    );

    let (complete, painted) = paint_excerpt(&mut app, "lead-a", "truncated", 54, 8);
    assert!(painted, "body rows should be acknowledgeable: {complete}");
    assert!(complete.contains("Visible **source**"), "{complete}");
    assert!(
        complete.contains("[Report excerpt truncated]"),
        "{complete}"
    );

    // A one-row body viewport can show only the separate footer. It is visible,
    // but cannot serve as evidence that any reply text was painted.
    app.desk.scroll = usize::MAX;
    let (footer_only, painted) = paint_excerpt(&mut app, "lead-a", "truncated", 54, 1);
    assert!(
        footer_only.contains("[Report excerpt truncated]"),
        "{footer_only}"
    );
    assert!(!footer_only.contains("Visible"), "{footer_only}");
    assert!(
        !painted,
        "synthetic truncation notice counted as reply text"
    );
}

#[test]
fn updates_scrolled_excerpt_requires_a_fresh_paint_and_acknowledges_its_exact_id() {
    let source = (0..60)
        .map(|index| format!("**line-{index:02}** with a long reply body"))
        .collect::<Vec<_>>()
        .join("\n\n");
    let mut app = populated();
    app.open_project_updates();
    load_updates(&mut app, vec![report("lead-a", "scrolled", 1)]);
    load_excerpt_text(&mut app, "lead-a", "scrolled", &source);
    paint(&mut app, 54, 28);
    app.key(key(KeyCode::Enter));
    assert!(paint(&mut app, 54, 28).contains("line-00"));
    let (x, y) = (app.desk.pane.x + 1, app.desk.pane.y + 3);
    app.mouse(MouseEventKind::ScrollDown, x, y);
    app.key(key(KeyCode::Char('a')));
    assert!(
        app.pending.is_none(),
        "wheel invalidation left stale ack evidence"
    );
    release_ack(&mut app, KeyCode::Char('a'));
    let scrolled = paint(&mut app, 54, 28);
    assert!(
        !scrolled.contains("line-00") && scrolled.contains("line-03"),
        "{scrolled}"
    );
    assert!(
        scrolled.contains("a ack"),
        "scrolled content was not acknowledgeable: {scrolled}"
    );
    app.key(key(KeyCode::Char('a')));
    assert_eq!(
        take_ack(&mut app).observed[0].delivery_id,
        "scrolled".into()
    );
}

#[test]
fn updates_advance_does_not_steal_focus_or_follow_an_unconfirmed_write() {
    let mut app = populated();
    app.open_project_updates();
    load_updates(
        &mut app,
        vec![report("lead-a", "first", 2), report("lead-b", "second", 1)],
    );
    load_excerpt(&mut app, "lead-a", "first");
    let a = key(KeyCode::Char('a'));
    let page = Page::Report("lead-a".into(), "first".into());
    paint(&mut app, 54, 28);
    app.key(key(KeyCode::Enter));
    paint(&mut app, 54, 28);
    app.key(a);
    let params = take_ack(&mut app);
    app.command_lane = CommandLane::Idle;
    app.complete(Completion::DeskWrite(
        DeskWrite::Acknowledge(params),
        Ok(DeskWriteResult::Acknowledged(Vec::new())),
    ));
    assert_eq!(app.desk.page(), Some(&page));
    assert!(app.notice_text().contains("not confirmed"));
    assert_eq!(app.desk_update_count(), Some(2));
    release_ack(&mut app, a.code);
    paint(&mut app, 54, 28);
    app.key(a);
    let params = take_ack(&mut app);
    app.key(key(KeyCode::Esc));
    paint(&mut app, 54, 28);
    app.key(key(KeyCode::Enter));
    assert_eq!(app.desk.page(), Some(&page));
    confirm_ack(&mut app, params);
    assert_eq!(
        app.desk.page(),
        Some(&page),
        "reopening an identical report still cancels deferred advancement"
    );
    assert_eq!(app.desk_update_count(), Some(1));
    assert!(!paint(&mut app, 54, 28).contains("a ack"));
}

fn report_button(app: &App, lead: bool) -> Rect {
    app.desk
        .hits
        .iter()
        .find(|hit| {
            matches!(
                (&hit.action, lead),
                (Action::Acknowledge(_), false) | (Action::ReportLead { .. }, true)
            )
        })
        .expect("report control must be painted")
        .area
}

fn click(app: &mut App, at: Rect) {
    app.mouse(MouseEventKind::Down(MouseButton::Left), at.x, at.y);
    app.mouse(MouseEventKind::Up(MouseButton::Left), at.x, at.y);
}

#[test]
fn updates_lead_key_and_click_navigate_then_acknowledge_only_the_displayed_report() {
    for mouse in [false, true] {
        let mut app = populated();
        app.paste("Keep this General draft");
        app.open_project_updates();
        load_updates(&mut app, vec![report("lead-a", "old", 1)]);
        load_excerpt(&mut app, "lead-a", "old");
        paint(&mut app, 40, 22);
        app.key(key(KeyCode::Enter));
        load_updates(&mut app, vec![report("lead-a", "new", 3)]);
        let detail = paint(&mut app, 40, 22);
        assert!(
            detail.contains("Updates / lead-a · Turn 1")
                && !detail.contains("Turn 3")
                && detail.contains("l Lead & ack"),
            "{detail}"
        );
        assert!(!detail.contains("Lead reply excerpt"), "{detail}");
        if mouse {
            let button = report_button(&app, true);
            click(&mut app, button);
        } else {
            app.key(KeyEvent::new_with_kind(
                KeyCode::Char('l'),
                KeyModifiers::NONE,
                KeyEventKind::Repeat,
            ));
            assert!(app.pending.is_none() && app.desk_is_open());
            app.key(key(KeyCode::Char('l')));
        }
        assert_eq!(app.selected, Some("lead-a".into()));
        assert_eq!(app.focus, Focus::Transcript);
        assert!(!app.desk_is_open());
        assert!(app.editor.text().is_empty());
        let params = take_ack(&mut app);
        assert_eq!(params.observed[0].delivery_id, "old".into());
        confirm_ack(&mut app, params);
        assert_eq!(app.selected, Some("lead-a".into()));
        assert!(!app.desk_is_open());
        assert!(!app.notice_text().contains("Report acknowledged"));
        assert_eq!(app.desk_update_count(), Some(1));
    }
}

#[test]
fn updates_lead_without_excerpt_or_after_cutoff_change_opens_without_ack() {
    for reason in ["loading", "unavailable", "covered"] {
        let mut app = populated();
        app.open_project_updates();
        load_updates(&mut app, vec![report("lead-a", "old", 1)]);
        paint(&mut app, 54, 28);
        app.key(key(KeyCode::Enter));
        if reason == "unavailable" {
            app.desk_excerpt_loaded(
                demi_protocol::project::LeadRepliesParams {
                    root_id: "director".into(),
                    lead_id: "lead-a".into(),
                    before: None,
                },
                "old".into(),
                Err("unavailable".into()),
            );
        } else if reason == "covered" {
            load_excerpt(&mut app, "lead-a", "old");
            let mut newer = report("lead-a", "new", 2);
            newer.checkpoint = Some("old".into());
            load_updates(&mut app, vec![newer]);
        }
        let detail = paint(&mut app, 54, 28);
        assert!(
            detail.contains("l Lead") && !detail.contains("& ack"),
            "{reason}: {detail}"
        );
        app.key(key(KeyCode::Char('l')));
        assert_eq!(app.selected, Some("lead-a".into()));
        assert!(app.pending.is_none());
        assert_eq!(app.desk_update_count(), Some(1));
    }
}

#[test]
fn updates_reopening_failed_excerpt_retries_only_its_exact_report() {
    let mut app = populated();
    app.open_project_updates();
    assert!(matches!(
        app.desk_update_work(),
        Some(Work::DeskRead(DeskRead::Updates(_)))
    ));
    load_updates(&mut app, vec![report("lead-a", "first", 1)]);
    paint(&mut app, 40, 22);
    app.key(key(KeyCode::Enter));
    let Some(Work::DeskRead(DeskRead::Excerpt { params, id })) = app.desk_update_work() else {
        panic!("expected exact excerpt request");
    };
    assert_eq!(id, "first".into());
    app.desk_excerpt_loaded(params.clone(), id.clone(), Err("unavailable".into()));
    let failed = paint(&mut app, 40, 22);
    assert!(failed.contains("Report excerpt unavailable."), "{failed}");
    assert!(!failed.contains("a ack"), "{failed}");
    app.key(key(KeyCode::Esc));
    let mut other = row("other-director");
    other.role = Role::Director;
    app.agents.push(other);
    app.desk_updates_loaded("other-director".into(), Ok(vec![]));
    load_updates(&mut app, vec![report("lead-a", "first", 1)]);
    assert!(
        app.desk_update_work().is_none(),
        "other directors' refreshes must not evict the failure and trigger a retry"
    );
    assert!(paint(&mut app, 40, 22).contains("Report excerpt unavailable."));
    app.key(key(KeyCode::Enter));
    assert!(matches!(
        app.desk_update_work(),
        Some(Work::DeskRead(DeskRead::Excerpt { params: retried, id: exact }))
            if retried.root_id == params.root_id && retried.lead_id == params.lead_id && exact == id
    ));
    assert!(paint(&mut app, 40, 22).contains("Loading report…"));
    load_excerpt(&mut app, "lead-a", "first");
    assert!(paint(&mut app, 40, 22).contains("a acknowledge"));
    app.key(key(KeyCode::Char('a')));
    assert_eq!(take_ack(&mut app).observed[0].delivery_id, id);
}

#[test]
fn updates_report_controls_require_fresh_paint_and_exact_navigation() {
    let mut app = populated();
    app.open_project_updates();
    load_updates(&mut app, vec![report("lead-a", "first", 1)]);
    load_excerpt(&mut app, "lead-a", "first");
    paint(&mut app, 54, 28);
    app.key(key(KeyCode::Enter));
    paint(&mut app, 54, 28);
    let a = report_button(&app, false);
    let l = report_button(&app, true);
    assert_eq!(a.width, 13);
    assert_eq!(l.width, 12);
    click(&mut app, Rect::new(a.right(), a.y, 1, 1));
    assert!(app.pending.is_none(), "gap is not a button");
    app.mouse(MouseEventKind::Down(MouseButton::Left), a.x, a.y);
    app.mouse(MouseEventKind::Up(MouseButton::Left), l.x, l.y);
    assert!(
        app.pending.is_none() && app.desk_is_open(),
        "cross-label release"
    );
    app.mouse(MouseEventKind::Down(MouseButton::Left), l.x, l.y);
    app.terminal_resized();
    paint(&mut app, 40, 22);
    app.mouse(MouseEventKind::Up(MouseButton::Left), l.x, l.y);
    assert!(
        app.pending.is_none() && app.desk_is_open(),
        "resize invalidated press"
    );
    app.key(key(KeyCode::Char('?')));
    click(&mut app, l);
    assert!(
        app.pending.is_none() && app.desk_is_open(),
        "help owns input"
    );
    app.key(key(KeyCode::Esc));
    paint(&mut app, 54, 28);
    app.agents.retain(|row| row.id.0 != "lead-a");
    app.key(key(KeyCode::Char('l')));
    click(&mut app, l);
    assert_eq!(app.selected, Some("director".into()));
    assert!(
        app.pending.is_none(),
        "removed lead cannot be opened or acknowledged"
    );
}

#[test]
fn updates_tiny_footer_uses_short_labels_and_hides_clipped_ack() {
    let mut app = populated();
    app.open_project_updates();
    load_updates(&mut app, vec![report("lead-a", "first", 1)]);
    load_excerpt(&mut app, "lead-a", "first");
    paint(&mut app, 40, 22);
    app.key(key(KeyCode::Enter));
    let mut terminal = Terminal::new(TestBackend::new(20, 7)).unwrap();
    terminal
        .draw(|frame| app.draw_project_desk(frame, frame.area(), false))
        .unwrap();
    assert_eq!(report_button(&app, false).width, 5);
    assert_eq!(report_button(&app, true).width, 12);
    let mut terminal = Terminal::new(TestBackend::new(40, 4)).unwrap();
    terminal
        .draw(|frame| app.draw_project_desk(frame, frame.area(), false))
        .unwrap();
    app.key(key(KeyCode::Char('a')));
    app.key(key(KeyCode::Char('l')));
    assert!(app.pending.is_none() && app.desk_is_open());
}

#[test]
fn updates_legacy_burst_is_fenced_across_confirmation_and_new_paint() {
    use std::time::Duration;
    let mut app = populated();
    let code = KeyCode::Char('a');
    app.open_project_updates();
    load_updates(
        &mut app,
        vec![report("lead-a", "first", 2), report("lead-b", "second", 1)],
    );
    load_excerpt(&mut app, "lead-a", "first");
    load_excerpt(&mut app, "lead-b", "second");
    paint(&mut app, 54, 28);
    app.key(key(KeyCode::Enter));
    paint(&mut app, 54, 28);
    let t = Instant::now();
    app.handle_desk_report_key(code, t);
    let params = take_ack(&mut app);
    confirm_ack(&mut app, params);
    paint(&mut app, 54, 28);
    for ms in [500, 700, 1100] {
        app.handle_desk_report_key(code, t + Duration::from_millis(ms));
        assert!(app.pending.is_none(), "ongoing byte-only burst");
    }
    release_ack(&mut app, code);
    app.handle_desk_report_key(code, t + Duration::from_millis(1101));
    assert_eq!(take_ack(&mut app).observed[0].delivery_id.0, "second");
}

#[test]
fn updates_legacy_burst_started_before_excerpt_paint_requires_a_fresh_press() {
    use std::time::Duration;

    let mut app = populated();
    app.open_project_updates();
    load_updates(&mut app, vec![report("lead-a", "first", 1)]);
    paint(&mut app, 54, 28);
    app.key(key(KeyCode::Enter));
    assert!(!paint(&mut app, 54, 28).contains("a ack"));

    let start = Instant::now();
    app.handle_desk_report_key(KeyCode::Char('a'), start);
    assert!(app.pending.is_none());
    load_excerpt(&mut app, "lead-a", "first");
    assert!(paint(&mut app, 54, 28).contains("a ack"));
    for ms in [300, 650] {
        app.handle_desk_report_key(KeyCode::Char('a'), start + Duration::from_millis(ms));
        assert!(app.pending.is_none());
    }
    release_ack(&mut app, KeyCode::Char('a'));
    app.handle_desk_report_key(KeyCode::Char('a'), start + Duration::from_millis(651));
    assert_eq!(take_ack(&mut app).observed[0].delivery_id, "first".into());
}

#[test]
fn updates_open_excerpt_disarms_once_covered_even_if_advancement_was_canceled() {
    for motion in [
        None,
        Some(MouseEventKind::ScrollDown),
        Some(MouseEventKind::ScrollUp),
    ] {
        let mut app = populated();
        app.open_project_updates();
        load_updates(&mut app, vec![report("lead-a", "old", 1)]);
        load_excerpt(&mut app, "lead-a", "old");
        paint(&mut app, 54, 28);
        app.key(key(KeyCode::Enter));
        let mut latest = report("lead-a", "new", 3);
        load_updates(&mut app, vec![latest.clone()]);
        assert!(paint(&mut app, 54, 28).contains("a ack"));
        if let Some(kind) = motion {
            let at = Position::new(app.desk.pane.x + 1, app.desk.pane.y + 1);
            // Wheel invalidates the painted ack target until the next draw.
            app.desk_mouse(kind, at);
            app.key(key(KeyCode::Char('a')));
            assert!(app.pending.is_none());
            release_ack(&mut app, KeyCode::Char('a'));
            assert!(paint(&mut app, 54, 28).contains("a ack"));
            app.key(key(KeyCode::Char('a')));
            let params = take_ack(&mut app);
            if kind == MouseEventKind::ScrollDown {
                app.desk_mouse(kind, at); // even while the receipt is pending
            } else {
                app.key(key(KeyCode::Down));
            }
            confirm_ack(&mut app, params);
            assert!(
                !paint(&mut app, 54, 28).contains("a ack"),
                "disarm before cutoff reload"
            );
            latest.checkpoint = Some("old".into());
        } else {
            // The refreshed cutoff has moved to an intermediate settlement.
            latest.checkpoint = Some("middle".into());
        }
        load_updates(&mut app, vec![latest]);
        assert_eq!(
            app.desk.page(),
            Some(&Page::Report("lead-a".into(), "old".into()))
        );
        assert!(!paint(&mut app, 54, 28).contains("a ack"));
        release_ack(&mut app, KeyCode::Char('a'));
        app.key(key(KeyCode::Char('a')));
        assert!(app.pending.is_none());
        assert_eq!(app.desk_update_count(), Some(1));
    }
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

fn rotate_topic_director(app: &mut App) {
    let mut row = app
        .agents
        .iter()
        .find(|row| row.id.0 == "director")
        .unwrap()
        .clone();
    row.conversation = Some(demi_protocol::conversation::Conversation {
        generation: 1,
        first_launch: 2,
        launch: 2,
        turn: 0,
    });
    app.notify(demi_protocol::daemon::Notification::Row(row));
}

#[test]
fn reset_uncertain_topic_retains_exact_operation_until_accepted_or_refused() {
    for (late, settled) in [
        (
            false,
            TopicSendState::Accepted {
                disposition: Disposition::Sent,
            },
        ),
        (true, TopicSendState::Refused),
    ] {
        let mut app = populated();
        let discussion = topic("one");
        select_topic(&mut app, discussion.clone());
        app.key(key(KeyCode::Char('i')));
        app.paste("Possibly posted before reset");
        app.key(key(KeyCode::Enter));
        let Some(Work::Send(send)) = app.pending.take() else {
            panic!("missing discussion send")
        };
        let op = send.topic.as_ref().unwrap().2.clone();
        let key_id = app.register_send(&send);
        let receipt = Receipt::Sent {
            key: key_id,
            id: send.id,
            result: Err(OperationError::Unconfirmed("old reply lost".into())),
        };
        let director = discussion.scope.director_id.clone();
        // Leave the discussion so a current-view refresh cannot masquerade as
        // a read triggered by the retired receipt.
        app.clear_active_topic();
        app.sync_editor_agent();
        if late {
            rotate_topic_director(&mut app);
            while app.desk_topic_work().is_some() {}
            app.complete_receipt(receipt);
            assert!(
                app.desk_topic_work().is_none(),
                "retired receipt scheduled a read"
            );
        } else {
            app.complete_receipt(receipt);
            rotate_topic_director(&mut app);
            assert!(
                app.desk_topic_work().is_none(),
                "queued old read survived reset"
            );
        }
        assert_eq!(
            app.exit_unconfirmed_topic_operations(),
            std::slice::from_ref(&op)
        );
        assert!(app.recovery_reminders().any(|(origin, text)| {
            *origin == crate::app::message::RecoveryOrigin::TopicSend(director.clone(), op.clone())
                && text.starts_with("Check:")
        }));
        select_topic(&mut app, discussion.clone());
        app.key(key(KeyCode::Char('i')));
        assert_eq!(app.editor.text(), "Possibly posted before reset");
        app.key(key(KeyCode::Enter));
        assert!(app.pending.is_none());

        let show = |app: &mut App, scope, operation_id, state| {
            app.desk_topic_history_loaded(
                TopicHistoryParams {
                    scope,
                    topic_id: discussion.id.clone(),
                    before: None,
                },
                Ok(TopicHistoryPage {
                    exchanges: vec![TopicExchange {
                        operation_id,
                        submitted_at: Timestamp(1),
                        text: "Possibly posted before reset".into(),
                        state,
                        opening: None,
                        reply: None,
                    }],
                    older_before: None,
                }),
            );
        };
        show(
            &mut app,
            TopicScope {
                lead_id: "lead-b".into(),
                ..discussion.scope.clone()
            },
            op.clone(),
            settled.clone(),
        );
        show(
            &mut app,
            discussion.scope.clone(),
            "other operation".into(),
            settled.clone(),
        );
        show(
            &mut app,
            discussion.scope.clone(),
            op.clone(),
            TopicSendState::Unconfirmed,
        );
        assert_eq!(
            app.exit_unconfirmed_topic_operations(),
            std::slice::from_ref(&op)
        );
        assert_eq!(app.editor.text(), "Possibly posted before reset");
        let accepted = matches!(settled, TopicSendState::Accepted { .. });
        show(&mut app, discussion.scope.clone(), op, settled);
        assert!(app.exit_unconfirmed_topic_operations().is_empty());
        assert_eq!(app.recovery_reminders().count(), 0);
        assert_eq!(app.editor.text().is_empty(), accepted);
        assert!(
            app.pending.is_none(),
            "history never reissues the operation"
        );
    }
}

fn settled_topic_history_survives_route_change(from_v2: bool, state: TopicSendState) {
    use demi_protocol::topics::{
        DirectorTopic, DirectorTopicHistoryParams, DirectorTopicsPage, DirectorTopicsParams,
        TopicOrigin,
    };

    let mut app = populated();
    let discussion = topic("same-project-discussion");
    let select = |app: &mut App, v2| {
        app.set_director_topics_available(v2);
        if v2 {
            app.open_project_desk();
            app.open_project_overview(discussion.scope.lead_id.clone());
            app.director_topics_loaded(
                DirectorTopicsParams {
                    director_id: discussion.scope.director_id.clone(),
                },
                Ok(DirectorTopicsPage {
                    topics: vec![DirectorTopic {
                        id: discussion.id.clone(),
                        director_id: discussion.scope.director_id.clone(),
                        title: discussion.title.clone(),
                        origin: TopicOrigin::Project {
                            lead_id: discussion.scope.lead_id.clone(),
                        },
                        linked_lead_id: None,
                    }],
                    session_guard: "fixture session guard".into(),
                }),
            );
            app.desk.select(Some(RowId::Topic(discussion.id.clone())));
            paint(app, 54, 28);
            app.key(key(KeyCode::Enter));
        } else {
            select_topic(app, discussion.clone());
        }
        assert_eq!(app.topic_id(), Some(&discussion.id));
        app.key(key(KeyCode::Char('i')));
    };
    select(&mut app, from_v2);
    app.paste("This is the same saved discussion");
    app.key(key(KeyCode::Enter));
    let Some(Work::Send(send)) = app.pending.take() else {
        panic!("missing discussion send")
    };
    let (route, _, op) = send.topic.as_ref().unwrap();
    assert_eq!(
        matches!(route, crate::app::TopicSendRoute::Director { .. }),
        from_v2
    );
    let receipt = app.register_send(&send);
    app.complete_receipt(Receipt::Sent {
        key: receipt,
        id: send.id.clone(),
        result: Err(OperationError::Unconfirmed(
            "reply lost before reconnect".into(),
        )),
    });
    app.clear_active_topic();
    app.sync_editor_agent();
    select(&mut app, !from_v2);
    app.key(key(KeyCode::Enter));
    assert!(
        app.pending.is_none(),
        "switching history routes did not settle the send"
    );

    let show = |app: &mut App, operation_id| {
        let page = Ok(TopicHistoryPage {
            exchanges: vec![TopicExchange {
                operation_id,
                submitted_at: Timestamp(1),
                text: send.text.clone(),
                state: state.clone(),
                opening: None,
                reply: None,
            }],
            older_before: None,
        });
        if from_v2 {
            app.desk_topic_history_loaded(
                TopicHistoryParams {
                    scope: discussion.scope.clone(),
                    topic_id: discussion.id.clone(),
                    before: None,
                },
                page,
            );
        } else {
            app.director_topic_history_loaded(
                DirectorTopicHistoryParams {
                    director_id: discussion.scope.director_id.clone(),
                    topic_id: discussion.id.clone(),
                    before: None,
                },
                page,
            );
        }
    };
    show(&mut app, "another operation".into());
    assert_eq!(
        app.exit_unconfirmed_topic_operations(),
        std::slice::from_ref(op)
    );
    assert_eq!(app.editor.text(), send.text);
    show(&mut app, op.clone());
    assert!(
        app.exit_unconfirmed_topic_operations().is_empty(),
        "exact operation still locked after route change"
    );
    assert_eq!(app.issue_origins().count(), 0);
    assert_eq!(
        app.editor.text().is_empty(),
        matches!(state, TopicSendState::Accepted { .. })
    );
    assert!(app.pending.is_none(), "history does not send");
}

#[test]
fn topic_receipt_crosses_legacy_send_to_v2_history() {
    settled_topic_history_survives_route_change(
        false,
        TopicSendState::Accepted {
            disposition: Disposition::Sent,
        },
    );
}

#[test]
fn topic_receipt_crosses_v2_send_to_legacy_history() {
    settled_topic_history_survives_route_change(true, TopicSendState::Refused);
}

#[test]
fn reset_uncertain_topic_first_send_does_not_retry_and_keeps_exact_undo() {
    use crate::app::TopicSendRoute;
    use demi_protocol::topics::{
        DirectorTopicHistoryParams, DirectorTopicsPage, DirectorTopicsParams, TopicOrigin,
    };

    let mut app = populated();
    app.set_director_topics_available(true);
    app.open_project_desk();
    app.open_project_overview("lead-a".into());
    app.new_project_topic();
    app.paste("Keep this draft");
    let id = app.topic_id().unwrap().clone();
    app.key(key(KeyCode::Enter));
    assert!(app.pending.is_none()); // no session proof, no send
    app.director_topics_loaded(
        DirectorTopicsParams {
            director_id: "director".into(),
        },
        Ok(DirectorTopicsPage {
            topics: vec![],
            session_guard: "exact session guard".into(),
        }),
    );
    app.key(key(KeyCode::Enter));
    let Some(Work::Send(first)) = app.pending.take() else {
        panic!("missing first send")
    };
    let Some((
        TopicSendRoute::Director {
            scope,
            create: Some(start),
        },
        topic,
        op,
    )) = first.topic.as_ref()
    else {
        panic!("missing exact create route")
    };
    assert_eq!(
        scope,
        &TopicScope {
            director_id: "director".into(),
            lead_id: "lead-a".into()
        }
    );
    assert_eq!(
        start.origin,
        TopicOrigin::Project {
            lead_id: "lead-a".into()
        }
    );
    assert_eq!(start.session_guard, "exact session guard");
    assert_eq!(topic, &id);
    let receipt = app.register_send(&first);
    app.complete_receipt(Receipt::Sent {
        key: receipt,
        id: "director".into(),
        result: Err(OperationError::Unconfirmed("connection lost".into())),
    });
    app.key(key(KeyCode::Enter));
    assert!(app.pending.is_none());
    assert_eq!(app.editor.text(), "Keep this draft");

    // No visible reservation is not grounds for replay. A new start slot
    // opens only on explicit n; the original remains a separate review row.
    app.new_project_topic();
    assert_ne!(app.topic_id(), Some(&id));
    assert!(app.editor.text().is_empty());
    app.key(key(KeyCode::Esc));
    app.key(key(KeyCode::Esc));
    app.key(key(KeyCode::Esc));
    assert_eq!(app.desk.page(), Some(&Page::Overview("lead-a".into())));
    assert!(paint(&mut app, 54, 28).contains("Unconfirmed discussion"));
    app.desk.select(Some(RowId::Topic(id.clone())));
    paint(&mut app, 54, 28);
    app.key(key(KeyCode::Enter));
    assert_eq!(app.topic_id(), Some(&id));
    app.key(key(KeyCode::Char('i')));
    assert_eq!(app.editor.text(), "Keep this draft");
    assert!(
        app.exit_topic_drafts()
            .iter()
            .any(|(_, label)| label.contains("Unconfirmed"))
    );

    use crate::app::message::{RecoveryOrigin, Severity};
    let unrelated = RecoveryOrigin::Send("director".into());
    app.recovery(
        unrelated.clone(),
        Severity::Error,
        "Separate uncertainty",
        "Unrelated send",
    );
    let params = DirectorTopicHistoryParams {
        director_id: "director".into(),
        topic_id: id,
        before: None,
    };
    let page = |operation_id| TopicHistoryPage {
        exchanges: vec![TopicExchange {
            operation_id,
            submitted_at: Timestamp(1),
            text: "Keep this draft".into(),
            state: TopicSendState::Accepted {
                disposition: Disposition::Sent,
            },
            opening: None,
            reply: None,
        }],
        older_before: None,
    };
    app.open_issues();
    paint(&mut app, 54, 28);
    app.key(key(KeyCode::Char('d')));
    assert_eq!(app.issue_origins().collect::<Vec<_>>(), [&unrelated]);
    rotate_topic_director(&mut app);
    assert_eq!(
        app.exit_unconfirmed_topic_operations(),
        std::slice::from_ref(op)
    );
    assert_eq!(app.issue_origins().collect::<Vec<_>>(), [&unrelated]);
    app.key(key(KeyCode::Char('u')));
    assert!(app.recovery_reminders().any(|(origin, text)| {
        *origin == RecoveryOrigin::TopicSend("director".into(), op.clone())
            && text.starts_with("Check:")
    }));
    app.director_topic_history_loaded(params.clone(), Ok(page("different operation".into())));
    assert_eq!(app.editor.text(), "Keep this draft");
    assert_eq!(app.issue_origins().count(), 2);
    paint(&mut app, 54, 28);
    release_ack(&mut app, KeyCode::Char('d'));
    app.key(key(KeyCode::Char('d')));
    assert_eq!(app.issue_origins().collect::<Vec<_>>(), [&unrelated]);
    app.director_topic_history_loaded(params, Ok(page(op.clone())));
    assert!(app.editor.text().is_empty());
    app.key(key(KeyCode::Char('u')));
    assert_eq!(app.issue_origins().collect::<Vec<_>>(), [&unrelated]);
    app.key(key(KeyCode::Esc));
    assert!(app.pending.is_none()); // read-side reconciliation never resends
    app.paste("New deliberate message");
    app.key(key(KeyCode::Enter));
    assert!(
        matches!(app.pending.take(), Some(Work::Send(next)) if matches!(next.topic, Some((TopicSendRoute::Director { create: None, .. }, _, _))))
    );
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
fn retired_set_aside_chords_do_not_change_desk_or_draft() {
    let mut app = populated();
    authority(&mut app, ProjectHandler::Director, 0);
    app.paste("General draft");
    app.open_project_desk();
    app.desk.select(Some(RowId::Lead("lead-a".into())));
    let pages = app.desk.pages.clone();
    let authorities = app
        .agents
        .iter()
        .map(|row| row.project_authority.clone())
        .collect::<Vec<_>>();
    let lifecycles = app
        .agents
        .iter()
        .map(|row| row.lifecycle.clone())
        .collect::<Vec<_>>();

    for suffix in ['s', 'f'] {
        app.key(key(KeyCode::Char(' ')));
        app.key(key(KeyCode::Char('p')));
        let menu = paint(&mut app, 80, 24);
        assert!(menu.contains("Space p · Project"), "{menu}");
        assert!(!menu.contains("Set aside"), "{menu}");
        assert!(
            crate::app::help::LeaderMenu::Project
                .bindings()
                .iter()
                .all(|binding| !matches!(binding.key, 's' | 'f'))
        );

        app.key(key(KeyCode::Char(suffix)));
        let hint = paint(&mut app, 80, 24);
        assert!(
            hint.contains(&format!("No command for p {suffix}")),
            "{hint}"
        );
        assert_eq!(app.desk.pages, pages, "{suffix}");
        assert!(matches!(
            app.leader.as_ref().map(|leader| leader.menu),
            Some(crate::app::help::LeaderMenu::Project)
        ));
        assert_eq!(app.selected, Some("director".into()));
        assert_eq!(app.editor.text(), "General draft");
        assert!(app.pending.is_none(), "{suffix}");
        assert_eq!(
            app.agents
                .iter()
                .map(|row| row.project_authority.clone())
                .collect::<Vec<_>>(),
            authorities,
            "{suffix}"
        );
        assert_eq!(
            app.agents
                .iter()
                .map(|row| row.lifecycle.clone())
                .collect::<Vec<_>>(),
            lifecycles,
            "{suffix}"
        );
        app.key(key(KeyCode::Esc));
        assert!(app.leader.is_none());
        assert_eq!(app.desk.pages, pages, "Escape must retain navigation");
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
    app.note_project_gap(&"lead-a".into());
    load_updates(&mut app, vec![report("lead-a", "latest", 4)]);
    app.open_project_desk();
    app.desk.select(Some(RowId::Lead("lead-a".into())));
    for (width, height) in [(40, 22), (40, 40), (54, 28), (80, 24), (120, 24)] {
        let view = paint(&mut app, width, height);
        for phrase in [
            question,
            "director handling",
            "▸ lead-a",
            "Inbox · Update !",
        ] {
            assert!(view.contains(phrase), "{width}×{height}: {phrase}: {view}");
        }
        if width == 120 {
            assert!(view.contains("History incomplete"), "{view}");
        }
        assert!(!view.contains("Draft held · General") && !view.contains("separate General draft"));
        assert!(!view.contains("private-native") && !view.contains("not-a-desk-preview"));
        assert!(!view.contains("New · Proj") && !view.contains("New · lead-a"));
    }
    app.key(key(KeyCode::Enter));
    let view = paint(&mut app, 54, 28);
    assert!(
        view.contains("lead-a")
            && !view.contains("lead chat")
            && !view.contains("Discuss with director"),
        "{view}"
    );
    assert!(view.contains(question) && !view.contains("New · lead-a"));
    assert_eq!(app.desk.selected(), Some(&RowId::Chat("lead-a".into())));
    for _ in 0..2 {
        app.key(key(KeyCode::Down));
        paint(&mut app, 54, 28);
    }
    assert_eq!(
        app.desk.selected(),
        Some(&RowId::Decision("exact-question".into()))
    );
    app.key(key(KeyCode::Enter));
    assert_eq!(app.inbox_detail_id(), Some(&"exact-question".into()));
    assert!(app.pending.is_none());
}

#[test]
fn narrow_project_rows_keep_lifecycle_and_draft_with_update_and_history_gap() {
    use crate::app::AgentDraft;
    use crate::editor::Editor;
    use demi_protocol::agent::{Lifecycle, StopReason};

    let mut app = populated();
    authority(&mut app, ProjectHandler::Director, 0);
    app.agents
        .iter_mut()
        .find(|row| row.id.0 == "lead-a")
        .unwrap()
        .lifecycle = Lifecycle::Stopped(StopReason::User);
    app.agents
        .iter_mut()
        .find(|row| row.id.0 == "lead-b")
        .unwrap()
        .lifecycle = Lifecycle::Parked { auto: None };
    app.drafts.insert(
        "lead-a".into(),
        AgentDraft {
            editor: Editor::new("Exact lead draft"),
            revision: 2,
        },
    );
    app.note_project_gap(&"lead-a".into());
    load_updates(
        &mut app,
        vec![report("lead-a", "one", 3), report("lead-b", "two", 2)],
    );
    app.open_project_desk();
    app.desk.select(Some(RowId::Lead("lead-a".into())));
    let view = paint(&mut app, 40, 40);
    assert!(
        view.contains("stopped ·") && view.contains("parked ·"),
        "{view}"
    );
    assert!(
        view.contains("Update !") && view.contains("director handling · Lead draft held"),
        "{view}"
    );
    assert!(!view.contains("Exact lead draft"), "{view}");
}

#[test]
fn phone_desk_update_never_replaces_current_worker_activity_with_old_success() {
    use demi_protocol::agent::{RunStatus, SettledTurnSummary};
    use demi_protocol::delivery::TurnStatus;

    let mut app = populated();
    authority(&mut app, ProjectHandler::Owner, 2);
    let row = &mut app.agents[1];
    row.name = "several long words".into();
    row.lifecycle = Lifecycle::Parked { auto: None };
    row.last_settled_turn = Some(SettledTurnSummary {
        turn: 7,
        status: TurnStatus::Done,
        report_outcome: Some(demi_protocol::agent::ReportOutcome::Complete),
    });
    app.agents[3].status = RunStatus::Tool;
    load_updates(&mut app, vec![report("lead-a", "one", 7)]);
    app.open_project_desk();
    app.desk.select(Some(RowId::Lead("lead-a".into())));
    let view = paint(&mut app, 40, 22);
    assert!(
        view.contains("Update") && view.contains("Worker active"),
        "{view}"
    );
    assert!(
        view.contains("#7: done") && !view.contains("parked · Last turn"),
        "{view}"
    );
    assert!(app.pending.is_none());
}

#[test]
fn wheel_steps_short_overview_and_chooser_without_opening() {
    let left = MouseButton::Left;
    for (page, next) in [
        (
            Page::Overview("lead-a".into()),
            RowId::Chat("worker".into()),
        ),
        (Page::ChooseCommand, RowId::Lead("lead-a".into())),
    ] {
        let mut app = populated();
        app.paste("Keep this draft");
        app.desk_open(page.clone(), None, false);
        let first = topic("first");
        app.desk_topics_loaded(first.scope.clone(), Ok(vec![first, topic("second")]));
        paint(&mut app, 54, 28);
        let hit = app
            .desk
            .hits
            .iter()
            .find(|hit| matches!(hit.action, Action::Row(_)))
            .unwrap()
            .area;
        app.mouse(MouseEventKind::Down(left), hit.x, hit.y);
        app.mouse(MouseEventKind::ScrollDown, hit.x, hit.y);
        assert_eq!(app.desk.selected(), Some(&next));
        assert!(app.desk.hits.is_empty(), "old geometry cannot activate");
        app.key(key(KeyCode::Enter));
        assert_eq!(app.desk.page(), Some(&page), "unpainted row cannot open");
        paint(&mut app, 54, 28);
        app.mouse(MouseEventKind::Up(left), hit.x, hit.y);
        assert_eq!(app.desk.selected(), Some(&next), "no stale press/release");
        assert_eq!(app.desk.page(), Some(&page));
        assert_eq!(app.desk.scroll, 0, "all rows fit");
        assert!(app.desk.selection_visible);
        assert!(!app.has_explicit_project_scope());
        assert!(app.topic_id().is_none());
        assert_eq!(app.selected, Some("director".into()));
        assert_eq!(app.editor.text(), "Keep this draft");
        assert!(app.pending.is_none());
    }
}

#[test]
fn wheel_steps_updates_but_only_pans_an_open_excerpt() {
    use demi_protocol::project::{LeadRepliesParams, LeadReplyHistoryPage};
    use serde_json::json;

    let mut app = populated();
    app.paste("Keep this draft");
    app.open_project_updates();
    let update = |lead: &str, id, turn| ProjectUpdate {
        scope: TopicScope {
            director_id: "director".into(),
            lead_id: lead.into(),
        },
        latest: DeliveryId::from(id),
        turn,
        settled_at: Timestamp(turn.into()),
        checkpoint: None,
    };
    app.desk_updates_loaded(
        "director".into(),
        Ok(vec![
            update("lead-a", "first", 2),
            update("lead-b", "second", 1),
        ]),
    );
    let excerpt = (0..50)
        .map(|i| format!("line-{i:02}\n\n"))
        .collect::<String>();
    let second = RowId::Report("lead-b".into(), "second".into());
    app.desk_excerpt_loaded(
        LeadRepliesParams {
            root_id: "director".into(),
            lead_id: "lead-b".into(),
            before: None,
        },
        "second".into(),
        Ok(
            serde_json::from_value::<LeadReplyHistoryPage>(json!({"replies":[{
                "id":"second", "seen":false, "result":{
                    "id":"lead-b", "name":"lead-b", "turn":1, "status":"done",
                    "text":excerpt, "truncated":false, "settledAt":1
                }
            }]}))
            .unwrap(),
        ),
    );
    paint(&mut app, 54, 28);
    assert_eq!(
        app.desk.selected(),
        Some(&RowId::Report("lead-a".into(), "first".into()))
    );
    let (x, y) = (app.desk.pane.x + 1, app.desk.pane.y + 3);
    app.mouse(MouseEventKind::ScrollDown, x, y);
    assert_eq!(app.desk.selected(), Some(&second));
    assert!(app.pending.is_none());
    assert!(
        app.desk.hits.is_empty(),
        "no stale Updates actions after stepping"
    );
    app.key(key(KeyCode::Enter));
    assert_eq!(app.desk.page(), Some(&Page::Updates));
    assert!(paint(&mut app, 54, 28).contains("› lead-b"));
    app.key(key(KeyCode::Enter));
    let page = Page::Report("lead-b".into(), "second".into());
    assert_eq!(app.desk.page(), Some(&page));
    assert!(paint(&mut app, 54, 28).contains("line-00"));
    app.mouse(MouseEventKind::ScrollDown, x, y);
    assert_eq!(app.desk.page(), Some(&page));
    let text = paint(&mut app, 54, 28);
    assert!(
        !text.contains("line-00") && text.contains("line-03"),
        "{text}"
    );
    app.key(key(KeyCode::Esc));
    assert_eq!(app.desk.selected(), Some(&second));
    assert_eq!(app.selected, Some("director".into()));
    assert_eq!(app.editor.text(), "Keep this draft");
    assert!(app.pending.is_none());
}

#[test]
fn regular_project_overview_help_leaves_handler_commands_in_space() {
    for (handler, label) in [
        (ProjectHandler::Director, "Take over"),
        (ProjectHandler::Owner, "Hand back"),
    ] {
        let mut app = populated();
        authority(&mut app, handler, 1);
        app.direct.quiet_supported = true;
        app.direct.quiet_take_supported = true;
        app.open_project_desk();
        app.open_project_overview("lead-a".into());
        app.help = true;
        let view = paint(&mut app, 54, 28);
        let popup = view
            .lines()
            .filter_map(|row| row.split('┃').nth(1))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            popup.contains("? · Project Overview")
                && popup.contains("Space commands")
                && popup.contains("Select a row")
                && popup.contains("Open the selected row"),
            "{view}"
        );
        for omitted in [
            "Space p h",
            "Space p c",
            "View the lead chat",
            "Discuss with",
            "New discussion",
            "Rename",
            label,
        ] {
            assert!(!popup.contains(omitted), "{view}");
        }
        app.key(key(KeyCode::Char(' ')));
        app.key(key(KeyCode::Char('p')));
        let view = paint(&mut app, 54, 28);
        assert!(
            view.contains("Space p · Project") && view.contains(&format!("h  {label}")),
            "{view}"
        );
        assert!(view.contains("n  Discuss with director"), "{view}");
        assert!(app.pending.is_none());
    }
}

#[test]
fn discussion_command_names_the_actual_director_at_phone_width() {
    let mut app = populated();
    app.agents
        .iter_mut()
        .find(|row| row.id == "director".into())
        .unwrap()
        .name = "Workshop 西".into();
    app.open_project_desk();
    app.open_project_overview("lead-a".into());
    app.key(key(KeyCode::Char(' ')));
    app.key(key(KeyCode::Char('p')));
    for (width, height) in [(40, 22), (54, 28), (120, 24)] {
        let view = paint(&mut app, width, height);
        assert!(
            view.contains("n  Discuss with Workshop 西"),
            "{width}x{height}: {view}"
        );
        assert!(!view.contains("n  New discussion"), "{view}");
    }
    assert_eq!(app.selected, Some("director".into()));
    assert!(app.pending.is_none());
}

#[test]
fn raw_project_suffix_cannot_reverse_a_completed_overview_toggle() {
    use crate::app::TransferCommand;
    use crate::worker::Work;
    use demi_protocol::authority::{TransferDisposition, TransferReceipt};

    let mut app = populated();
    authority(&mut app, ProjectHandler::Director, 0);
    app.direct.quiet_supported = true;
    app.direct.quiet_take_supported = true;
    app.open_project_desk();
    let lead = AgentId::from("lead-a");
    app.open_project_overview(lead.clone());
    let view = paint(&mut app, 40, 22);
    assert!(!view.contains("Take over"), "{view}");
    let toggle = |app: &mut App| {
        for ch in [' ', 'p'] {
            app.key(key(KeyCode::Char(ch)));
        }
        paint(app, 40, 22);
        app.key(key(KeyCode::Char('h')));
    };
    toggle(&mut app);
    let Some(Work::ProjectTransfer {
        operation_id,
        command: TransferCommand::TakeQuiet(p),
        ..
    }) = app.pending.take()
    else {
        panic!("the full chord must take over the exact Overview project");
    };
    assert_eq!(p.lead_id, lead);
    assert_eq!(p.expected_revision, 0);

    // A legacy terminal can report an auto-repeated `h` as another Press.
    // The first command completed, and the inverse is now genuinely current.
    authority(&mut app, ProjectHandler::Owner, 1);
    let observed = app.project_authority_for(&lead).unwrap();
    app.direct_transfer_completed(
        lead.clone(),
        operation_id.clone(),
        Ok(TransferReceipt {
            operation_id,
            authority: observed,
            disposition: TransferDisposition::Applied,
            note_status: None,
        }),
    );
    for _ in 0..3 {
        let view = paint(&mut app, 40, 22);
        assert!(!view.contains("Hand back"), "{view}");
        app.key(key(KeyCode::Char('h')));
        assert!(app.pending.is_none(), "bare h cannot reverse the transfer");
    }
    toggle(&mut app);
    assert!(matches!(
        app.pending.as_ref(),
        Some(Work::ProjectTransfer { command: TransferCommand::HandbackQuiet(p), .. })
            if p.lead_id == lead && p.expected_revision == 1
    ));
}

#[test]
fn overview_discussion_rename_fences_painted_id_and_title() {
    use demi_protocol::topics::{
        DirectorTopic, DirectorTopicsPage, DirectorTopicsParams, TopicOrigin,
    };

    let mut app = populated();
    app.set_director_topics_available(true);
    let root = AgentId::from("director");
    let lead = AgentId::from("lead-a");
    let id = TopicId::from("topic-one");
    let load = |app: &mut App, title: &str| {
        app.director_topics_loaded(
            DirectorTopicsParams {
                director_id: root.clone(),
            },
            Ok(DirectorTopicsPage {
                topics: vec![
                    DirectorTopic {
                        id: id.clone(),
                        director_id: root.clone(),
                        title: title.into(),
                        origin: TopicOrigin::Project {
                            lead_id: lead.clone(),
                        },
                        linked_lead_id: None,
                    },
                    DirectorTopic {
                        id: "legacy".into(),
                        director_id: root.clone(),
                        title: "Legacy".into(),
                        origin: TopicOrigin::Director,
                        linked_lead_id: Some(lead.clone()),
                    },
                ],
                session_guard: "exact session guard".into(),
            }),
        );
    };
    let keys = |app: &mut App, text: &str| {
        for ch in text.chars() {
            app.key(key(KeyCode::Char(ch)));
        }
    };
    app.open_project_desk();
    app.open_project_overview(lead.clone());
    load(&mut app, "Original title");
    for row in [RowId::Topic("legacy".into()), RowId::Chat(lead.clone())] {
        app.desk.select(Some(row));
        paint(&mut app, 40, 22);
        keys(&mut app, " p");
        let menu = paint(&mut app, 40, 22);
        assert!(!menu.contains("Rename"), "{menu}");
        app.key(key(KeyCode::Esc));
    }

    app.desk.select(Some(RowId::Topic(id.clone())));
    paint(&mut app, 40, 22);
    keys(&mut app, "r");
    assert_eq!(app.desk.page(), Some(&Page::Overview(lead.clone())));
    keys(&mut app, " p");
    let menu = paint(&mut app, 40, 22);
    assert!(menu.contains("r  Rename discussion"), "{menu}");

    load(&mut app, "Changed elsewhere");
    paint(&mut app, 40, 22);
    keys(&mut app, "r");
    assert!(app.leader.is_none());
    assert_eq!(app.desk.page(), Some(&Page::Overview(lead.clone())));
    assert!(app.pending.is_none());

    keys(&mut app, " pr");
    assert_eq!(
        app.desk.page(),
        Some(&Page::RenameTopic(id.clone(), "Changed elsewhere".into()))
    );
    load(&mut app, "Changed again");
    app.key(key(KeyCode::Enter));
    assert!(app.pending.is_none());

    // The project-origin topic keeps its actual rename route even when its
    // lead also has a creation receipt and a separate project name fence.
    app.key(key(KeyCode::Esc));
    app.agents
        .iter_mut()
        .find(|row| row.id == lead)
        .unwrap()
        .lightweight_name_revision = Some(2);
    app.desk.select(Some(RowId::Topic(id.clone())));
    paint(&mut app, 54, 28);
    keys(&mut app, " pr");
    assert_eq!(
        app.desk.page(),
        Some(&Page::RenameTopic(id.clone(), "Changed again".into()))
    );
    app.key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
    app.paste("Renamed discussion");
    app.key(key(KeyCode::Enter));
    assert!(matches!(
        app.pending.as_ref(),
        Some(Work::DeskWrite(DeskWrite::RenameTopic(params)))
            if params.director_id == root && params.topic_id == id
                && params.expected_title == "Changed again" && params.title == "Renamed discussion"
    ));
}
