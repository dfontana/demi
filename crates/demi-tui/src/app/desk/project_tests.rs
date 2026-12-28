mod files;
mod mcp;

use super::tests::{key, paint, populated};
use super::*;
use crate::app::host::{DeskRead, DeskReadResult};
use crate::app::test_support::row;
use crate::app::{Link, sync::CommandLane};
use crate::worker::{Completion, Receipt};
use demi_protocol::daemon::{ResumeResult, WriterReview};
use demi_protocol::project::{
    ProjectCreateParams, ProjectCreateStatusParams, ProjectCreated, ProjectLaunchOptions,
    ProjectRenamed,
};

fn app() -> App {
    let mut app = populated();
    app.focus = Focus::Transcript;
    app.link.lists_due = false;
    app.command_lane = CommandLane::Idle;
    app.direct_snapshot(true);
    app.set_lightweight_projects_available(true);
    app.set_project_repository_available(true);
    app
}

fn keys(app: &mut App, keys: &str) {
    for ch in keys.chars() {
        app.key(key(KeyCode::Char(ch)));
    }
}

fn enter(app: &mut App) {
    app.key(key(KeyCode::Enter));
}
fn esc(app: &mut App) {
    app.key(key(KeyCode::Esc));
}
fn create(app: &mut App, text: &str) -> (ProjectCreateParams, ProjectCreateStatusParams) {
    app.paste(text);
    paint(app, 54, 28);
    enter(app);
    let Some(Work::ProjectCreate(params)) = app.pending.take() else {
        panic!("expected exact create")
    };
    let status = ProjectCreateStatusParams {
        director_id: params.director_id.clone(),
        operation_id: params.operation_id.clone(),
    };
    (params, status)
}

fn receipt(key: &ProjectCreateStatusParams) -> ProjectCreated {
    ProjectCreated {
        director_id: key.director_id.clone(),
        operation_id: key.operation_id.clone(),
        lead_id: "new-lead".into(),
        name: "Demo repo".into(),
    }
}

fn add_lead(app: &mut App, root: &AgentId, handler: ProjectHandler) {
    let mut lead = row("new-lead");
    lead.name = "Demo repo".into();
    lead.parent_id = Some(root.clone());
    lead.lightweight_name_revision = Some(1);
    lead.project_authority = Some(ProjectAuthority {
        director_id: root.clone(),
        lead_id: lead.id.clone(),
        revision: 1,
        handler,
    });
    app.agents.push(lead);
}

fn interrupted(app: &mut App, id: &str) {
    app.agents
        .iter_mut()
        .find(|row| row.id.0 == id)
        .unwrap()
        .lifecycle = Lifecycle::Interrupted { reason: None };
}

fn writer_review(app: &mut App, launch: u32, token: &str) {
    let Some(Work::Resume(plan)) = app.pending.take() else {
        panic!("expected exact Resume");
    };
    assert!(plan.writer_review.is_none());
    app.complete(Completion::Resumed(
        plan,
        Ok(ResumeResult {
            writer_review: Some(WriterReview {
                launch,
                token: token.into(),
            }),
            recovered_after_reboot: false,
        }),
    ));
}

#[test]
fn desk_resume_uses_general_not_the_suspended_chat_and_has_a_painted_review() {
    let mut app = app();
    let root = AgentId::from("director");
    let lead = AgentId::from("lead-a");
    interrupted(&mut app, "director");
    interrupted(&mut app, "lead-a");
    app.selected = Some(lead.clone());
    app.sync_editor_agent();
    app.editor.set_text("unsent lead draft");
    keys(&mut app, " w");
    assert_eq!(app.desk.selected(), Some(&RowId::Lead(lead.clone())));
    keys(&mut app, " ar");
    assert!(app.pending.is_none(), "Desk lead is not an addressed chat");
    if app.leader.is_some() {
        esc(&mut app);
    }
    keys(&mut app, "k");
    assert_eq!(app.desk.selected(), Some(&RowId::General(root.clone())));
    let view = paint(&mut app, 40, 22);
    assert!(
        view.contains("Interrupted") && view.contains("Space a r resume director"),
        "{view}"
    );
    keys(&mut app, " a");
    let menu = paint(&mut app, 40, 22);
    assert!(
        menu.contains("director · one agent") && menu.contains("Resume director"),
        "{menu}"
    );
    assert!(!menu.contains("Attach to Pi"), "{menu}");
    keys(&mut app, "r");
    assert!(matches!(&app.pending, Some(Work::Resume(plan)) if plan.id() == &root));
    writer_review(&mut app, 7, "opaque-review");
    keys(&mut app, "y");
    assert!(
        app.pending.is_none(),
        "the initial key cannot confirm an unpainted review"
    );
    for (cols, rows) in [(40, 22), (54, 28), (120, 24)] {
        let view = paint(&mut app, cols, rows);
        let words = view.split_whitespace().collect::<Vec<_>>().join(" ");
        for meaning in [
            "Confirm old writer stopped",
            "Agent ID: director",
            "Prior writer launch: 7",
            "same machine could not be verified",
            "Two writers can damage this session",
            "y Confirm & resume",
            "Esc Cancel",
        ] {
            assert!(
                words.contains(meaning),
                "missing {meaning:?} at {cols}×{rows}: {view}"
            );
        }
        assert!(
            !view.contains("opaque-review"),
            "the protocol token is not UI"
        );
    }
    keys(&mut app, "y");
    let Some(Work::Resume(plan)) = app.pending.take() else {
        panic!("painted confirmation should queue one exact Resume");
    };
    assert_eq!(plan.id(), &root);
    assert_eq!(plan.writer_review.as_ref().unwrap().token, "opaque-review");
    app.complete(Completion::Resumed(plan, Ok(ResumeResult::default())));
    assert!(app.notice_text().contains("old writer confirmed stopped"));
    assert_eq!(app.selected, Some(lead));
    assert_eq!(app.editor.text(), "unsent lead draft");
}

#[test]
fn serial_resume_reviews_do_not_carry_tokens_between_targets_or_retry_a_stale_review() {
    let mut app = app();
    interrupted(&mut app, "director");
    interrupted(&mut app, "lead-a");
    keys(&mut app, " ar"); // General chat, without opening Desk.
    writer_review(&mut app, 3, "director-review");
    paint(&mut app, 40, 22);
    esc(&mut app);
    assert!(app.pending.is_none());
    assert!(matches!(
        app.agents[0].lifecycle,
        Lifecycle::Interrupted { .. }
    ));

    app.selected = Some("lead-a".into());
    app.sync_editor_agent();
    keys(&mut app, " ar");
    writer_review(&mut app, 4, "lead-review");
    let view = paint(&mut app, 40, 22);
    assert!(
        view.contains("Agent ID: lead-a") && view.contains("Prior writer launch: 4"),
        "{view}"
    );
    app.agents[1].held = 1;
    keys(&mut app, "y");
    assert!(app.pending.is_none());
    let view = paint(&mut app, 40, 22);
    assert!(
        view.contains("Writer review expired") && !view.contains("Confirm & resume"),
        "{view}"
    );
    esc(&mut app);
    app.agents[1].held = 0;

    keys(&mut app, " ar");
    writer_review(&mut app, 4, "current-lead-review");
    paint(&mut app, 40, 22);
    app.paste("y");
    keys(&mut app, "y");
    assert!(
        app.pending.is_none(),
        "paste cannot accept or leave an armed review"
    );
    esc(&mut app);

    keys(&mut app, " ar");
    writer_review(&mut app, 4, "current-lead-review");
    paint(&mut app, 40, 22);
    keys(&mut app, "y");
    let Some(Work::Resume(plan)) = app.pending.take() else {
        panic!("expected lead confirmation");
    };
    assert_eq!(plan.id().0, "lead-a");
    assert_eq!(
        plan.writer_review.as_ref().unwrap().token,
        "current-lead-review"
    );
    app.complete(Completion::Resumed(
        plan,
        Err(OperationError::Refused(
            "writer review expired; use Resume again".into(),
        )),
    ));
    assert!(app.notice_text().contains("writer review expired"));
    assert!(app.pending.is_none() && app.quit_confirmation.is_none());
    assert!(matches!(
        app.agents[0].lifecycle,
        Lifecycle::Interrupted { .. }
    ));
    assert!(matches!(
        app.agents[1].lifecycle,
        Lifecycle::Interrupted { .. }
    ));
}

#[test]
fn a_late_writer_review_does_not_replace_the_new_chat() {
    let mut app = app();
    interrupted(&mut app, "director");
    keys(&mut app, " ar");
    app.selected = Some("lead-b".into());
    app.sync_editor_agent();
    app.editor.set_text("second target draft");
    writer_review(&mut app, 7, "director-review");
    assert!(
        app.notice_text()
            .contains("Writer review for director not opened")
    );
    assert!(app.pending.is_none() && app.quit_confirmation.is_none());
    assert_eq!(app.selected, Some("lead-b".into()));
    assert_eq!(app.editor.text(), "second target draft");
}

#[test]
fn verified_reboot_resume_returns_a_receipt_without_a_review() {
    let mut app = app();
    interrupted(&mut app, "director");
    keys(&mut app, " ar");
    let Some(Work::Resume(plan)) = app.pending.take() else {
        panic!("expected exact Resume");
    };
    app.complete(Completion::Resumed(
        plan,
        Ok(ResumeResult {
            recovered_after_reboot: true,
            writer_review: None,
        }),
    ));
    assert_eq!(
        app.notice_text(),
        "Resume requested for director after reboot"
    );
    assert!(app.pending.is_none() && app.quit_confirmation.is_none());
}

#[test]
fn choose_target_has_a_distinct_general_row_without_projects() {
    let mut app = app();
    app.agents.truncate(1);
    let root = AgentId::from("director");
    app.open_project_command_target();
    let view = paint(&mut app, 40, 22);
    assert!(
        view.contains("Choose target for commands") && view.contains("General"),
        "{view}"
    );
    assert_eq!(app.desk.selected(), Some(&RowId::General(root.clone())));
    assert_eq!(
        app.desk_rows()
            .into_iter()
            .map(|row| row.id)
            .collect::<Vec<_>>(),
        vec![RowId::General(root)]
    );
}

#[test]
fn general_command_target_routes_artifacts_without_retargeting_chat_or_draft() {
    use crate::app::help::LeaderAction;

    let mut app = app();
    app.focus_input();
    app.paste("General draft stays here");
    app.editor.handle_key(key(KeyCode::Left));
    app.editor.handle_key(key(KeyCode::Esc));
    assert!(app.global_shortcuts_available());
    let caret = app.editor.cursor_offset();
    let root = app.selected.clone().unwrap();

    keys(&mut app, " p");
    assert_eq!(app.desk.page(), Some(&Page::ChooseCommand));
    let chooser = paint(&mut app, 54, 28);
    assert!(
        chooser.contains("Choose target") && chooser.contains("General"),
        "{chooser}"
    );
    assert_eq!(app.desk.selected(), Some(&RowId::General(root.clone())));
    assert_eq!(
        app.desk_rows()
            .into_iter()
            .map(|row| row.id)
            .collect::<Vec<_>>(),
        vec![
            RowId::General(root.clone()),
            RowId::Lead("lead-a".into()),
            RowId::Lead("lead-b".into()),
        ],
        "only the exact director's verified direct project leads are candidates"
    );
    enter(&mut app);

    assert_eq!(app.desk.page(), None);
    assert_eq!(
        app.leader.as_ref().map(|leader| leader.menu),
        Some(crate::app::help::LeaderMenu::Project)
    );
    assert_eq!(app.desk_general_command_target(), Some(root.clone()));
    assert_eq!(app.key_project_target(), None);
    assert_eq!(app.key_artifacts_target(), Some(root.clone()));
    assert!(app.leader_action_visible(LeaderAction::Artifacts));
    assert!(app.key_project_reader_available(LeaderAction::Artifacts));
    for action in [
        LeaderAction::LookAtLead,
        LeaderAction::NewTopic,
        LeaderAction::RenameOverview,
        LeaderAction::ToggleHandler,
        LeaderAction::CheckHandler,
        LeaderAction::Review,
        LeaderAction::Workspace,
    ] {
        assert!(!app.leader_action_visible(action), "{action:?}");
    }
    let menu = paint(&mut app, 54, 28);
    assert!(
        menu.contains("Space p · General")
            && menu.contains("General · director")
            && menu.contains("Artifacts"),
        "{menu}"
    );
    for hidden in [
        "Look at lead",
        "Discuss with",
        "New discussion",
        "Rename project",
        "Project handler",
        "Handler status",
        "Set aside",
        "Set aside list",
        "External review",
        "Workspace",
    ] {
        assert!(!menu.contains(hidden), "unexpected {hidden:?} in:\n{menu}");
    }
    assert_eq!(app.focus, Focus::Input);
    assert_eq!(app.selected.as_ref(), Some(&root));
    assert_eq!(app.editor.text(), "General draft stays here");
    assert_eq!(app.editor.cursor_offset(), caret);
    assert!(app.pending.is_none());

    esc(&mut app);
    assert_eq!(app.focus, Focus::Input);
    assert_eq!(app.selected.as_ref(), Some(&root));
    assert_eq!(app.editor.text(), "General draft stays here");
    assert_eq!(app.editor.cursor_offset(), caret);
    assert!(!app.has_explicit_command_target());

    app.open_project_desk();
    let lead = AgentId::from("lead-a");
    app.desk.select(Some(RowId::Lead(lead.clone())));
    assert_eq!(app.key_project_target(), Some(lead.clone()));
    assert_eq!(app.key_artifacts_target(), Some(lead));
    assert_eq!(app.key_general_artifacts_target(), None);
}

#[test]
fn zero_project_target_chooser_help_lists_only_its_keys() {
    let mut app = app();
    let root = app.selected.clone().unwrap();
    app.agents.retain(|row| row.id == root);
    app.set_director_topics_available(true);
    keys(&mut app, " p");
    paint(&mut app, 40, 22);
    assert_eq!(app.desk.selected(), Some(&RowId::General(root)));
    app.key(key(KeyCode::Char('?')));
    let screen = paint(&mut app, 40, 22);
    assert!(
        screen.contains("? · Choose target") && screen.contains("Open target actions"),
        "{screen}"
    );
    assert!(
        !screen.contains("Rename selected project") && !screen.contains("New project"),
        "{screen}"
    );
    app.key(key(KeyCode::Esc));
    assert_eq!(app.desk.page(), Some(&Page::ChooseCommand));
}

#[test]
fn a_general_command_menu_cancels_when_its_director_target_changes() {
    let mut app = app();
    app.focus_input();
    app.editor.handle_key(key(KeyCode::Esc));
    keys(&mut app, " p");
    paint(&mut app, 54, 28);
    enter(&mut app);
    assert!(app.leader.is_some());
    assert!(app.desk_general_command_target().is_some());

    app.agents
        .iter_mut()
        .find(|row| row.id == AgentId::from("director"))
        .unwrap()
        .role = demi_protocol::agent::Role::Worker;
    app.key(key(KeyCode::Char('a')));

    assert!(app.leader.is_none());
    assert!(!app.has_explicit_command_target());
    assert_eq!(app.focus, Focus::Input);
    assert!(app.pending.is_none());
}

#[test]
fn new_project_help_and_leader_show_director_not_selected_worker() {
    for (cols, rows) in [(120, 24), (54, 28), (40, 22)] {
        let mut app = app();
        app.desk_open_chat("worker".into());
        keys(&mut app, " wn");
        esc(&mut app);
        for (chord, title) in [
            ("?", "? · New project"),
            (" ", "Space · Leader"),
            (" c", "Space c · Chat"),
        ] {
            keys(&mut app, chord);
            let screen = paint(&mut app, cols, rows);
            assert!(
                screen
                    .lines()
                    .any(|line| line.contains(title) && line.contains("Under director")),
                "{cols}×{rows} {title}:\n{screen}"
            );
            esc(&mut app);
        }
        assert_eq!(app.selected, Some("worker".into()));
        assert!(app.pending.is_none());
    }
}

#[test]
fn new_project_is_local_scoped_and_stashable_at_phone_sizes() {
    for (cols, rows) in [(40, 22), (54, 28)] {
        let mut app = app();
        app.editor.set_text("A General draft that must survive");
        let general = app.selected.clone();
        keys(&mut app, " n");
        assert_eq!(app.selected, general);
        let page = paint(&mut app, cols, rows);
        for cue in ["New project", "Under director", "Enter send", "INSERT"] {
            assert!(page.contains(cue), "missing {cue}:\n{page}");
        }
        assert!(!page.contains("Project details"), "{page}");
        assert!(!page.contains("Unsent · no workspace or session"), "{page}");
        assert!(!page.contains("General draft"));
        assert!(app.pending.is_none());
        enter(&mut app); // empty does not create
        assert!(app.pending.is_none());
        app.paste("Discuss the project");
        esc(&mut app);
        keys(&mut app, " cs");
        assert!(paint(&mut app, cols, rows).contains("Stashed"));
        esc(&mut app);
        assert_eq!(app.editor.text(), "A General draft that must survive");
        app.open_project_desk();
        assert!(paint(&mut app, cols, rows).contains("n resume project draft"));
        keys(&mut app, "n");
        esc(&mut app);
        keys(&mut app, " cs");
        assert!(paint(&mut app, cols, rows).contains("Discuss the project"));
        keys(&mut app, " q");
        let page = paint(&mut app, cols, rows);
        assert!(
            page.contains("Quit Demi?") && page.contains("Unsaved local work"),
            "{page}"
        );
        assert!(app.pending.is_none());
    }
}

fn finish_launch_hints(app: &mut App) {
    app.set_project_launch_options_available(true);
    let Work::DeskRead(request @ DeskRead::ProjectLaunchOptions { .. }) = app
        .project_launch_options_work()
        .expect("read-only launch hints")
    else {
        panic!("not a launch hints read");
    };
    app.desk_read_done(
        request,
        Ok(DeskReadResult::ProjectLaunchOptions(ProjectLaunchOptions {
            default_model: Some("fake/default".into()),
            default_thinking: Some("medium".into()),
            thinking_levels: vec!["off".into(), "medium".into(), "xhigh".into()],
            observed_models: vec!["fake/recent".into(), "fake/default".into()],
        })),
    );
}

#[test]
fn local_shared_pickers_freeze_options_on_enter_not_selection() {
    for (cols, rows) in [(40, 22), (54, 28), (40, 40), (80, 24), (120, 24)] {
        let mut app = app();
        app.editor.set_text("General belongs to another scope");
        keys(&mut app, " n");
        finish_launch_hints(&mut app);
        let page = paint(&mut app, cols, rows);
        assert!(
            page.contains("Inherit") && page.contains("fake/default") && page.contains("Thinking"),
            "{page}"
        );
        keys(&mut app, "/model");
        assert!(paint(&mut app, cols, rows).contains("Choose a project launch model"));
        enter(&mut app);
        assert!(paint(&mut app, cols, rows).contains("fake/recent"));
        assert!(app.pending.is_none());
        app.paste("fake/my/exact-model");
        assert!(paint(&mut app, cols, rows).contains("fake/my/exact-model"));
        enter(&mut app);
        assert!(app.pending.is_none());
        assert_eq!(app.project_draft_editor().unwrap().0.text(), "");
        app.paste(" Plan this project.  \n\nKeep punctuation: * ** [x](#link) ");
        esc(&mut app);
        keys(&mut app, " ct");
        let picker = paint(&mut app, cols, rows);
        assert!(
            picker.contains("Choose launch thinking") && !picker.contains("Enter send"),
            "{picker}"
        );
        keys(&mut app, "of");
        assert!(paint(&mut app, cols, rows).contains("› off"));
        enter(&mut app);
        assert!(app.pending.is_none());
        assert_eq!(app.editor.text(), "General belongs to another scope");
        let first = paint(&mut app, cols, rows);
        assert!(first.contains("Request · off"), "{first}");
        assert!(first.contains("Request · fake/my/exact-model"), "{first}");
        enter(&mut app);
        let Some(Work::ProjectCreate(params)) = app.pending.take() else {
            panic!("exact create")
        };
        assert_eq!(params.model.as_deref(), Some("fake/my/exact-model"));
        assert_eq!(params.thinking.as_deref(), Some("off"));
        assert_eq!(
            params.text,
            " Plan this project.  \n\nKeep punctuation: * ** [x](#link) "
        );
        assert!(app.project_create_dispatchable(&params));
        let tampered = ProjectCreateParams {
            model: Some("fake/default".into()),
            ..params.clone()
        };
        assert!(!app.project_create_dispatchable(&tampered));
        app.set_project_launch_options_available(false);
        assert!(!app.project_create_dispatchable(&params));
    }
}

#[test]
fn launch_thinking_filter_is_local_and_rejects_stale_row_presses() {
    let mut app = app();
    keys(&mut app, " n");
    finish_launch_hints(&mut app);
    app.paste("/thinking xh");
    paint(&mut app, 40, 22);
    enter(&mut app);
    let view = paint(&mut app, 40, 22);
    assert!(
        view.contains("Search: xh") && view.contains("› xhigh"),
        "{view}"
    );
    let (rows, _) = app.hit_rects.picker_rows.unwrap();
    app.mouse(MouseEventKind::Down(MouseButton::Left), rows.x, rows.y);
    app.paste("j");
    app.mouse(MouseEventKind::Up(MouseButton::Left), rows.x, rows.y);
    enter(&mut app);
    assert!(paint(&mut app, 40, 22).contains("No matching levels"));
    assert!(app.pending.is_none());
    app.key(key(KeyCode::Backspace));
    enter(&mut app);
    assert!(
        app.popup.picker.is_some(),
        "a stale paint can't authorize the new row"
    );
    for _ in 0..2 {
        app.key(key(KeyCode::Backspace));
    }
    assert!(paint(&mut app, 40, 22).contains("› Inherit"));
    esc(&mut app);
    assert_eq!(app.project_draft_editor().unwrap().0.text(), "/thinking xh");
    assert!(app.pending.is_none());
}

#[test]
fn launch_picker_fits_real_choices_and_shows_the_exact_long_model() {
    for (width, height) in [(40, 22), (54, 28)] {
        let mut app = app();
        keys(&mut app, " n");
        finish_launch_hints(&mut app);
        let shared = format!("fake/{}", "common".repeat(17));
        let first = format!("{shared}/north-zebra");
        let second = format!("{shared}/south-wolf");
        app.paste("/model");
        paint(&mut app, width, height);
        enter(&mut app);
        let page = paint(&mut app, width, height);
        assert!(
            page.contains("Choose launch model") && page.contains("Inherit"),
            "{page}"
        );
        assert_eq!(app.hit_rects.picker.width, width);
        assert!(app.hit_rects.picker.height <= 7); // three real rows + outline and keys
        app.paste(&second);
        let page = paint(&mut app, width, height);
        let joined: String = page
            .chars()
            .filter(|ch| !ch.is_whitespace() && *ch != '│')
            .collect();
        assert!(
            joined.contains(&second) && !joined.contains(&first),
            "{page}"
        );
        assert!(app.hit_rects.project_picker_choice.is_some());
        app.terminal_resized();
        paint(&mut app, width, 6);
        enter(&mut app);
        assert!(
            app.popup.picker.is_some(),
            "must see exact untruncated ID first"
        );
        paint(&mut app, width, height);
        let (rows, _) = app.hit_rects.picker_rows.unwrap();
        app.mouse(MouseEventKind::Down(MouseButton::Left), rows.x + 1, rows.y);
        app.mouse(MouseEventKind::Drag(MouseButton::Left), rows.x + 1, rows.y);
        app.mouse(MouseEventKind::Up(MouseButton::Left), rows.x + 1, rows.y);
        assert!(app.popup.picker.is_some());
        app.mouse(MouseEventKind::Down(MouseButton::Left), rows.x + 1, rows.y);
        app.mouse(MouseEventKind::Up(MouseButton::Left), rows.x + 1, rows.y);
        assert!(app.popup.picker.is_none());
        assert!(app.pending.is_none());
        app.paste("A retained body");
        app.set_project_launch_options_available(false);
        esc(&mut app);
        keys(&mut app, " cm");
        assert!(paint(&mut app, width, height).contains("Inherit"));
        enter(&mut app); // explicitly clear the override without editing the body
        assert!(app.pending.is_none());
        assert_eq!(
            app.project_draft_editor().unwrap().0.text(),
            "A retained body"
        );
    }
}

#[test]
fn project_control_feedback_is_themed_in_desk_not_general() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = app();
    app.editor.set_text("Do not leak General into this draft");
    keys(&mut app, " n");
    app.paste("/compact");
    enter(&mut app);
    let mut terminal = Terminal::new(TestBackend::new(40, 22)).unwrap();
    terminal.draw(|frame| app.draw(frame)).unwrap();
    let buffer = terminal.backend().buffer();
    let row = (0..22)
        .find(|&y| {
            let text: String = (0..40).map(|x| buffer[(x, y)].symbol()).collect();
            text.starts_with("Command not run: no project session")
        })
        .expect("the project-local command refusal is painted");
    assert_eq!(buffer[(0, row)].fg, theme::ATTENTION.fg.unwrap());
    assert_eq!(app.editor.text(), "Do not leak General into this draft");
    assert!(app.pending.is_none());
}

#[test]
fn launch_choices_and_late_hints_stay_in_their_exact_visit_and_scope() {
    let mut app = app();
    let first_id = app.selected.clone();
    let mut peer = row("peer");
    peer.role = Role::Director;
    app.agents.push(peer);
    keys(&mut app, " n");
    app.set_project_launch_options_available(true);
    let Some(Work::DeskRead(old)) = app.project_launch_options_work() else {
        panic!("on-demand hints")
    };
    esc(&mut app);
    esc(&mut app);
    keys(&mut app, " n");
    app.desk_read_done(old, Err("old request must not appear".into()));
    finish_launch_hints(&mut app);
    app.paste("/model fake/special");
    enter(&mut app);
    paint(&mut app, 40, 22);
    enter(&mut app);
    assert!(app.pending.is_none());
    app.paste("P1 body");
    esc(&mut app);
    keys(&mut app, " cs");
    assert!(paint(&mut app, 40, 22).contains("Stashed"));
    esc(&mut app);
    app.selected = Some("peer".into());
    app.sync_editor_agent();
    app.focus = Focus::Transcript;
    keys(&mut app, " n");
    assert!(app.project_draft_editor().unwrap().0.text().is_empty());
    finish_launch_hints(&mut app);
    assert!(!paint(&mut app, 40, 22).contains("fake/special"));
    esc(&mut app);
    esc(&mut app);
    app.selected = first_id;
    app.sync_editor_agent();
    app.focus = Focus::Transcript;
    keys(&mut app, " n");
    esc(&mut app);
    keys(&mut app, " cs");
    assert_eq!(app.project_draft_editor().unwrap().0.text(), "P1 body");
    assert!(paint(&mut app, 40, 22).contains("fake/special"));
    assert!(app.pending.is_none());
}

#[test]
fn local_completion_inserts_an_absolute_reference_without_sending() {
    use crate::app::Listing;
    use crate::files::{Entry, Source};
    let mut app = app();
    let launch = std::path::PathBuf::from("/tui launch");
    app.popup.launch_dir = Some(launch.clone());
    keys(&mut app, " n");
    app.paste("Read @rea");
    app.popup.listings.insert(
        Source::Walk(launch),
        Listing::Ready(vec![
            Entry {
                path: "reading notes.md".into(),
            },
            Entry {
                path: "read\"bad.md".into(),
            },
        ]),
    );
    let page = paint(&mut app, 54, 28);
    assert!(
        page.contains("reading notes.md") && !page.contains("bad.md"),
        "{page}"
    );
    enter(&mut app);
    assert!(app.pending.is_none());
    assert_eq!(
        app.project_draft_editor().unwrap().0.text(),
        "Read @\"/tui launch/reading notes.md\" "
    );
    let tap = MouseEventKind::Down(MouseButton::Left);
    let layout = app.hit_rects.input_rect;
    app.mouse(tap, layout.x + 1, layout.y);
    assert!(app.pending.is_none());
    paint(&mut app, 54, 28);
    enter(&mut app);
    assert!(matches!(app.pending, Some(Work::ProjectCreate(_))));
}

#[test]
fn repository_field_preserves_prompt_cancel_blank_enter_and_explicit_clear() {
    let mut app = app();
    keys(&mut app, " n");
    app.paste("/repo @/tmp/external project");
    enter(&mut app);
    assert!(app.pending.is_none());
    let first = "/tmp/external project".to_owned();
    assert_eq!(app.project_draft_repository(), Some(first.as_str()));
    app.paste("Keep this project prompt untouched");
    let prompt = app.project_draft_editor().unwrap().0.text();

    esc(&mut app);
    keys(&mut app, " cr");
    assert!(app.project_repository_field_active());
    assert_eq!(app.project_draft_editor().unwrap().0.text(), prompt);
    let page = paint(&mut app, 40, 22);
    assert!(page.contains("Repository ·"), "{page}");
    assert!(page.contains("Repository path · @ completes"), "{page}");
    assert!(
        page.contains("^X clear") && !page.contains("Enter send"),
        "{page}"
    );
    enter(&mut app); // Blank Enter is not an implicit clear or send.
    assert!(app.project_repository_field_active());
    assert!(app.pending.is_none());
    assert_eq!(app.project_draft_repository(), Some(first.as_str()));
    assert_eq!(app.project_draft_editor().unwrap().0.text(), prompt);

    // Space belongs to the active path editor, not a global leader/menu.
    app.key(key(KeyCode::Char(' ')));
    assert_eq!(app.project_repository_field_editor().unwrap().0.text(), " ");
    assert!(app.leader.is_none() && !app.help);
    // Cancel is immediate and leaves both the previous selection and prompt.
    esc(&mut app);
    assert!(!app.project_repository_field_active());
    assert_eq!(app.project_draft_repository(), Some(first.as_str()));
    assert_eq!(app.project_draft_editor().unwrap().0.text(), prompt);

    // The picker exposes an explicit clear even with a nonempty prompt.
    keys(&mut app, " cr");
    let mut clear = key(KeyCode::Char('x'));
    clear.modifiers = crossterm::event::KeyModifiers::CONTROL;
    app.key(clear);
    assert!(!app.project_repository_field_active());
    assert_eq!(app.project_draft_repository(), None);
    assert_eq!(app.project_draft_editor().unwrap().0.text(), prompt);
    assert!(app.pending.is_none());
}

#[test]
fn inline_repository_reference_is_local_and_clear_requires_a_single_line() {
    let mut app = app();
    app.popup.launch_dir = Some("/launch".into());
    keys(&mut app, " n");
    for (command, path) in [
        (
            "/repo   @/tmp/repo with spaces/  ",
            "/tmp/repo with spaces/",
        ),
        ("/repo /tmp/literal repo ", "/tmp/literal repo "),
        (
            "/repo  @' leading and trailing '  ",
            "/launch/ leading and trailing ",
        ),
        ("/repo  \"clear\" ", "/launch/clear"),
    ] {
        app.paste(command);
        assert!(
            app.at_query().is_none(),
            "inline /repo does not complete as chat"
        );
        enter(&mut app);
        assert!(app.pending.is_none());
        assert_eq!(app.project_draft_repository(), Some(path));
        assert!(app.project_draft_editor().unwrap().0.text().is_empty());
    }
    for command in ["/repo\nclear", "/repo /tmp/repo\n", "/repo\t/tmp/repo"] {
        app.paste(command);
        enter(&mut app);
        assert_eq!(app.project_draft_repository(), Some("/launch/clear"));
        assert_eq!(app.project_draft_editor().unwrap().0.text(), command);
        assert!(app.pending.is_none());
        app.project_draft_edit(|editor| editor.set_text(""));
    }
    app.paste("/repo  clear  ");
    enter(&mut app);
    assert_eq!(app.project_draft_repository(), None);
    assert!(app.project_draft_editor().unwrap().0.text().is_empty());
    assert!(app.pending.is_none());
}

#[test]
fn picker_keeps_unmarked_whitespace_and_at_signs_literal() {
    let mut app = app();
    app.popup.launch_dir = Some("/launch".into());
    keys(&mut app, " n");
    esc(&mut app);
    keys(&mut app, " cr");
    app.paste(" @literal");
    assert!(app.at_query().is_none());
    enter(&mut app);
    assert_eq!(app.project_draft_repository(), Some("/launch/ @literal"));

    keys(&mut app, " cr");
    app.paste("/tmp/repo @literal ");
    app.key(key(KeyCode::Left));
    assert!(app.at_query().is_none());
    enter(&mut app);
    assert_eq!(app.project_draft_repository(), Some("/tmp/repo @literal "));
    assert!(app.pending.is_none());
}

#[test]
fn repository_source_row_opens_picker_and_has_no_hits_when_field_owns_input() {
    let mut app = app();
    keys(&mut app, " n");
    let view = paint(&mut app, 54, 28);
    assert!(
        view.contains("Repository · none") && view.contains("/repo"),
        "{view}"
    );
    let hit = app
        .desk
        .hits
        .iter()
        .find(|hit| matches!(hit.action, Action::ProjectRepository(..)))
        .unwrap()
        .area;
    app.mouse(MouseEventKind::Down(MouseButton::Left), hit.x, hit.y);
    app.mouse(MouseEventKind::Up(MouseButton::Left), hit.x, hit.y);
    assert!(app.project_repository_field_active());
    paint(&mut app, 54, 28);
    assert!(
        app.desk.hits.iter().all(|hit| !matches!(
            hit.action,
            Action::ProjectRepository(..) | Action::ProjectPrompt(..)
        )),
        "repository field is the only active composer"
    );
}

#[test]
fn repository_source_is_wired_to_create_and_retained_on_refusal() {
    let mut app = app();
    keys(&mut app, " n");
    let source = "/tmp/very/long/tree/external repository";
    let command = format!("/repo @{source}");
    app.paste(&command);
    enter(&mut app);
    assert_eq!(app.project_draft_repository(), Some(source));
    let (params, status) = create(&mut app, "Inspect this source");
    assert_eq!(params.repository.as_deref(), Some(source));
    assert!(app.project_create_dispatchable(&params));

    app.project_create_done(
        status,
        Err(OperationError::Refused(
            "not the exact root of a registered JJ checkout".into(),
        )),
    );
    assert_eq!(app.project_draft_repository(), Some(source));
    assert_eq!(
        app.project_draft_editor().unwrap().0.text(),
        "Inspect this source"
    );
    let page = paint(&mut app, 40, 22);
    assert!(page.contains("Start refused · draft kept"), "{page}");
    assert!(
        page.contains("Repository ·") && page.contains("external repository"),
        "{page}"
    );

    esc(&mut app);
    keys(&mut app, " cr");
    app.paste(&format!("@{source}/ "));
    enter(&mut app);
    assert!(paint(&mut app, 54, 28).contains("Start refused · draft kept"));
    keys(&mut app, " cr");
    app.paste("\"unfinished");
    enter(&mut app);
    assert!(app.project_repository_field_active());
    assert!(
        app.notice_text()
            .contains("close the quoted repository path")
    );
    assert!(paint(&mut app, 54, 28).contains("Start refused · draft kept"));
    esc(&mut app);
    assert!(paint(&mut app, 54, 28).contains("Start refused · draft kept"));

    app.operation_issue(
        RecoveryOrigin::TruncatedNotice,
        Severity::Warning,
        "Other diagnostic",
        "Keep the unrelated notice and Issue",
    );
    keys(&mut app, " cr");
    app.paste("/tmp/new source");
    enter(&mut app);
    let page = paint(&mut app, 54, 28);
    assert!(!page.contains("Unsent · no workspace or session"), "{page}");
    assert!(!page.contains("registered JJ checkout"), "{page}");
    assert_eq!(app.project_draft_repository(), Some("/tmp/new source"));
    assert_eq!(
        app.project_draft_editor().unwrap().0.text(),
        "Inspect this source"
    );
    assert!(app.pending.is_none());
    assert!(app.notice_text().contains("Other diagnostic"));
    assert_eq!(app.issue_origins().count(), 1);
}

#[test]
fn repository_replace_and_clear_retire_the_attempt_without_sending() {
    for (command, expected) in [
        ("/repo /tmp/replacement", Some("/tmp/replacement")),
        ("/repo clear", None),
        ("", None), // Ctrl+x in the picker.
    ] {
        let mut app = app();
        keys(&mut app, " n");
        app.paste("/repo /tmp/old");
        enter(&mut app);
        let (_, status) = create(&mut app, "A draft to retain");
        app.project_create_done(
            status,
            Err(OperationError::NotAttempted(
                "Director context changed".into(),
            )),
        );
        assert!(paint(&mut app, 54, 28).contains("Start not attempted · draft kept"));
        if command.is_empty() {
            esc(&mut app);
            keys(&mut app, " cr");
            app.key(KeyEvent::new(
                KeyCode::Char('x'),
                crossterm::event::KeyModifiers::CONTROL,
            ));
            assert_eq!(
                app.project_draft_editor().unwrap().0.text(),
                "A draft to retain"
            );
        } else {
            app.project_draft_edit(|editor| editor.set_text(command));
            enter(&mut app);
            assert!(app.project_draft_editor().unwrap().0.text().is_empty());
        }
        let page = paint(&mut app, 54, 28);
        assert!(!page.contains("Unsent · no workspace or session"), "{page}");
        assert!(!page.contains("Director context changed"), "{page}");
        assert_eq!(app.project_draft_repository(), expected);
        assert!(app.pending.is_none());
    }
}

#[test]
fn repository_choice_moves_with_stashed_project_prompt() {
    let mut app = app();
    keys(&mut app, " n");
    app.paste("/repo /tmp/stashed source");
    enter(&mut app);
    app.paste("Stashed project prompt");
    esc(&mut app);
    keys(&mut app, " cs");
    let stashed = paint(&mut app, 54, 28);
    assert!(
        stashed.contains("Stashed") && stashed.contains("Repository · none"),
        "{stashed}"
    );
    assert_eq!(app.project_draft_repository(), None);
    keys(&mut app, " cs");
    assert_eq!(
        app.project_draft_editor().unwrap().0.text(),
        "Stashed project prompt"
    );
    assert_eq!(app.project_draft_repository(), Some("/tmp/stashed source"));
}

#[test]
fn repository_path_preserves_exact_spelling_and_expands_only_one_tilde_prefix() {
    let mut app = app();
    let launch = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    app.popup.launch_dir = Some(launch.path().to_path_buf());
    app.popup.home = Some(home.path().to_path_buf());
    keys(&mut app, " n");
    esc(&mut app);
    keys(&mut app, " cr");
    app.paste("~/~/repo");
    enter(&mut app);
    let expanded = home.path().join("~/repo").to_str().unwrap().to_owned();
    assert_eq!(app.project_draft_repository(), Some(expanded.as_str()));
    keys(&mut app, " cr");
    app.paste("~//repo");
    enter(&mut app);
    assert_eq!(app.project_draft_repository(), Some(expanded.as_str()));
    assert_eq!(
        app.project_repository_field_editor().unwrap().0.text(),
        "~//repo"
    );
    assert!(app.project_draft_editor().unwrap().0.text().is_empty());
}

#[test]
fn repository_path_parser_preserves_exact_spelling_and_quoted_spaces() {
    use super::project_start::repository_path;

    let home = std::path::Path::new("/home/owner");
    let launch = std::path::Path::new("/launch/cwd");
    assert_eq!(
        repository_path("~/~/repo", Some(launch), Some(home)).unwrap(),
        "/home/owner/~/repo"
    );
    assert!(repository_path("~//repo", Some(launch), Some(home)).is_err());
    assert_eq!(
        repository_path("/outside/repo/../repo ", Some(launch), Some(home)).unwrap(),
        "/outside/repo/../repo "
    );
    for (raw, expected) in [
        ("@/outside/repo/  ", "/outside/repo/"),
        ("@/outside/repo with spaces  ", "/outside/repo with spaces"),
        ("\"/outside/repo \"  ", "/outside/repo "),
        ("@\"/outside/repo/ \" ", "/outside/repo/ "),
        (
            "' leading and trailing '\u{a0}",
            "/launch/cwd/ leading and trailing ",
        ),
    ] {
        assert_eq!(
            repository_path(raw, Some(launch), Some(home)).unwrap(),
            expected
        );
    }
    for raw in [
        "@  ",
        "\"\" ",
        "\"/outside/repo ",
        "/outside/repo\n",
        "@/outside/repo\t",
        "@/outside/repo\u{2028}",
    ] {
        assert!(
            repository_path(raw, Some(launch), Some(home)).is_err(),
            "{raw:?}"
        );
    }
}

#[test]
fn repository_source_and_cwd_do_not_imply_a_managed_workspace() {
    for name_revision in [Some(1), None] {
        let mut app = app();
        let root = AgentId::from("director");
        let lead = AgentId::from("new-lead");
        add_lead(&mut app, &root, ProjectHandler::Owner);
        let row = app.agents.iter_mut().find(|row| row.id == lead).unwrap();
        row.lightweight_name_revision = name_revision;
        row.project_repository =
            name_revision.map(|_| "/outside/a/very/long/tree/checkout source".into());
        row.cwd = "/private/scratch/demi/lead".into();
        app.editor.set_text("Keep General draft");
        app.open_project_overview(lead.clone());
        let view = paint(&mut app, 40, 22);
        if name_revision.is_some() {
            assert!(
                view.contains("Repository ·") && view.contains("checkout source"),
                "{view}"
            );
            assert!(
                view.contains("No workspace") && !view.contains("ws:"),
                "{view}"
            );
        }
        assert!(app.review_workspace(&lead).is_none());
        keys(&mut app, " pw");
        let view = paint(&mut app, 54, 28);
        assert!(view.contains("Workspace · view only"), "{view}");
        assert!(view.contains("No managed workspace"), "{view}");
        assert!(view.contains("/private/scratch/demi/lead"), "{view}");
        assert_eq!(app.selected, Some(root));
        assert_eq!(app.editor.text(), "Keep General draft");
        assert!(app.pending.is_none());
    }
}

#[test]
fn first_send_requires_a_visible_exact_draft_and_a_fresh_gesture() {
    let mut app = app();
    keys(&mut app, " n");
    app.paste("First prompt · no invisible send");
    let tiny = paint(&mut app, 54, 6);
    assert!(!tiny.contains("Enter send"));
    enter(&mut app);
    assert!(app.pending.is_none());
    esc(&mut app);
    paint(&mut app, 54, 28);
    let button = app
        .desk
        .hits
        .iter()
        .find(|hit| matches!(hit.action, Action::ProjectPrompt(_)))
        .unwrap()
        .area;
    app.mouse(MouseEventKind::Down(MouseButton::Left), button.x, button.y);
    keys(&mut app, "?");
    assert!(app.help);
    esc(&mut app);
    paint(&mut app, 54, 28);
    app.mouse(MouseEventKind::Up(MouseButton::Left), button.x, button.y);
    assert!(app.pending.is_none());
    // A changed draft is not the intent painted at the last button.
    app.paste(" updated");
    enter(&mut app);
    assert!(app.pending.is_none());
    paint(&mut app, 54, 28);
    enter(&mut app);
    assert!(matches!(app.pending, Some(Work::ProjectCreate(_))));
}

#[test]
fn unsupported_slash_never_falls_through_to_a_start_or_general() {
    for text in [
        "/compact",
        " \t/mcp unexpected-argument",
        "/skill:unknown argument",
        "!echo hello",
        "/model fake/x",
    ] {
        let mut app = app();
        keys(&mut app, " n");
        app.paste(text);
        paint(&mut app, 40, 22);
        enter(&mut app);
        assert!(app.pending.is_none(), "{text}");
        assert!(app.popup.picker.is_none(), "{text}");
        assert_eq!(app.project_draft_editor().unwrap().0.text(), text);
        assert!(app.editor.text().is_empty());
        if text == "/compact" {
            assert!(paint(&mut app, 40, 22).contains("Command not run: no project session"));
        }
    }
}

#[test]
fn external_editor_targets_only_the_unsent_draft() {
    let mut app = app();
    app.editor.set_text("Unrelated General input");
    keys(&mut app, " n");
    app.paste("Original");
    app.external_editor = |_, text| Ok(format!("{text} edited"));
    app.key(KeyEvent::new(
        KeyCode::Char('g'),
        crossterm::event::KeyModifiers::CONTROL,
    ));
    assert_eq!(
        app.project_draft_editor().unwrap().0.text(),
        "Original edited"
    );
    app.dismiss_project_desk();
    assert_eq!(app.editor.text(), "Unrelated General input");
    app.open_project_prompt();
    assert_eq!(
        app.project_draft_editor().unwrap().0.text(),
        "Original edited"
    );
    assert!(app.pending.is_none());
}

#[test]
fn exact_creation_and_current_owner_row_open_the_real_chat() {
    let mut app = app();
    app.editor.set_text("Do not consume General");
    keys(&mut app, " n");
    let text = "/home/owner/repo is the project.\nStart by reading it.  ";
    let (params, key) = create(&mut app, text);
    assert_eq!(params.text, text);
    assert_eq!(params.director_id.0, "director");
    assert!(
        params.repository.is_none(),
        "no repository is bound by default"
    );
    app.complete_receipt(Receipt::ProjectCreated {
        key: key.clone(),
        result: Ok(receipt(&key)),
    });
    assert_eq!(app.selected.as_ref(), Some(&key.director_id));
    assert!(paint(&mut app, 40, 22).contains("Created"));
    add_lead(&mut app, &key.director_id, ProjectHandler::Owner);
    app.link.lists_due = false;
    app.try_open_created_project();
    assert_eq!(app.selected, Some("new-lead".into()));
    assert!(app.editor.text().is_empty());
    let page = paint(&mut app, 40, 22);
    assert!(
        page.contains("Discussion · no workspace") && page.contains("You handling"),
        "{page}"
    );
    assert!(app.can_hand_back());
    assert_eq!(
        app.project_first_prompt(&key.director_id, &"new-lead".into())
            .map(|(_, copy)| copy),
        Some(text)
    );
    assert_eq!(
        app.drafts.get(&key.director_id).unwrap().editor.text(),
        "Do not consume General"
    );
    assert!(app.pending.is_none());
}

#[test]
fn unknown_start_reads_only_and_late_status_cannot_take_over_another_visit() {
    let mut app = app();
    keys(&mut app, " n");
    let (_, key) = create(&mut app, "The uncertain prompt");
    let mut wrong = receipt(&key);
    wrong.operation_id = "different-op".into();
    app.complete_receipt(Receipt::ProjectCreated {
        key: key.clone(),
        result: Ok(wrong),
    });
    assert!(paint(&mut app, 40, 22).contains("no resend"));
    assert_eq!(
        app.exit_project_create_checks(),
        vec![(key.director_id.clone(), key.operation_id.clone())]
    );
    enter(&mut app);
    assert!(app.pending.is_none());
    assert!(
        matches!(app.project_create_status_work(), Some(Work::DeskRead(DeskRead::ProjectCreateStatus(k))) if k == key)
    );
    app.project_create_status_done(key.clone(), Ok(DeskReadResult::ProjectCreateStatus(None)));
    assert!(paint(&mut app, 40, 22).contains("The uncertain prompt"));
    enter(&mut app);
    assert!(
        matches!(app.project_create_status_work(), Some(Work::DeskRead(DeskRead::ProjectCreateStatus(k))) if k == key)
    );
    esc(&mut app);
    app.open_project_desk();
    keys(&mut app, "n");
    add_lead(&mut app, &key.director_id, ProjectHandler::Owner);
    app.project_create_status_done(
        key.clone(),
        Ok(DeskReadResult::ProjectCreateStatus(Some(receipt(&key)))),
    );
    app.link.lists_due = false;
    app.try_open_created_project();
    assert_eq!(app.selected.as_ref(), Some(&key.director_id));
    assert!(app.exit_project_create_checks().is_empty());
    enter(&mut app); // explicitly open, never resend
    assert_eq!(app.selected, Some("new-lead".into()));
    assert!(app.pending.is_none());
}

#[test]
fn definite_refusal_shows_wrapped_reason_and_keeps_editable_draft() {
    let mut app = app();
    keys(&mut app, " n");
    let (_, key) = create(&mut app, "Leave this exact draft in the editor");
    app.complete_receipt(Receipt::ProjectCreated {
        key,
        result: Err(OperationError::Refused(
            "This director cannot create a project because max_depth=0".into(),
        )),
    });
    for (w, h) in [(40, 22), (54, 28)] {
        let view = paint(&mut app, w, h);
        for text in [
            "Start refused · draft kept",
            "max_depth=0",
            "Leave this exact draft",
            "Enter send",
        ] {
            assert!(view.contains(text), "missing {text}: {view}");
        }
    }
    app.paste(" updated");
    paint(&mut app, 54, 28);
    enter(&mut app);
    assert!(
        matches!(app.pending.take(), Some(Work::ProjectCreate(p)) if p.text.ends_with(" updated"))
    );
}

#[test]
fn confirmed_start_can_be_released_by_manual_open_or_done_after_removal() {
    for manual in [true, false] {
        let mut app = app();
        keys(&mut app, " n");
        app.paste("Independent stashed prompt");
        esc(&mut app);
        keys(&mut app, " csi");
        let (_, key) = create(&mut app, "Already submitted project prompt");
        esc(&mut app); // cancel the automatic opening visit
        add_lead(&mut app, &key.director_id, ProjectHandler::Owner);
        app.complete_receipt(Receipt::ProjectCreated {
            key: key.clone(),
            result: Ok(receipt(&key)),
        });
        app.link.lists_due = false;
        if manual {
            app.desk_open_chat("new-lead".into());
        }
        app.agents.retain(|r| r.id.0 != "new-lead");
        app.desk_open_chat(key.director_id);
        keys(&mut app, " n");
        let view = paint(&mut app, 40, 22);
        if !manual {
            assert!(view.contains("d done"), "{view}");
            keys(&mut app, "d");
        }
        let view = paint(&mut app, 40, 22);
        assert!(
            !view.contains("Unsent · no workspace or session")
                && !view.contains("Already submitted"),
            "{view}"
        );
        esc(&mut app);
        keys(&mut app, " cs");
        assert!(paint(&mut app, 40, 22).contains("Independent stashed prompt"));
        assert!(app.pending.is_none());
    }
}

#[test]
fn offline_director_and_stale_rename_do_not_submit() {
    let mut app = app();
    keys(&mut app, " n");
    app.paste("Draft survives offline");
    app.link.connected = false;
    enter(&mut app);
    assert!(app.pending.is_none());
    app.link.connected = true;
    app.link.state = Link::Up;
    esc(&mut app);
    esc(&mut app);
    add_lead(&mut app, &"director".into(), ProjectHandler::Owner);
    app.open_project_desk();
    app.desk.select(Some(RowId::Lead("new-lead".into())));
    paint(&mut app, 54, 28);
    keys(&mut app, "r");
    assert!(paint(&mut app, 54, 28).contains("Rename project"));
    let lead = app
        .agents
        .iter_mut()
        .find(|r| r.id.0 == "new-lead")
        .unwrap();
    lead.lightweight_name_revision = Some(2);
    lead.name = "Already renamed".into();
    enter(&mut app);
    assert!(app.pending.is_none());
    esc(&mut app);
    esc(&mut app);
    paint(&mut app, 54, 28);
    keys(&mut app, "r");
    assert_eq!(
        app.desk.page(),
        Some(&Page::RenameProject("new-lead".into(), 2))
    );
    esc(&mut app);
    keys(&mut app, "ciw"); // revise the form; it remains bound to this lead
    app.paste("New Project Name");
    enter(&mut app);
    let Some(Work::DeskWrite(DeskWrite::RenameProject(params))) = app.pending.take() else {
        panic!("expected rename")
    };
    assert_eq!(params.lead_id.0, "new-lead");
    assert_eq!(params.director_id.0, "director");
    assert_eq!(params.expected_name_revision, 2);
    app.desk_write_done(
        DeskWrite::RenameProject(params.clone()),
        Ok(DeskWriteResult::ProjectRenamed(ProjectRenamed {
            director_id: params.director_id,
            lead_id: params.lead_id,
            name: params.name,
            name_revision: 3,
        })),
    );
    assert_eq!(app.desk.page(), Some(&Page::Projects));
}

#[test]
fn overview_project_rename_fences_same_id_revisions_and_stays_off_other_pages() {
    use crate::app::help::LeaderAction;

    for (cols, rows) in [(40, 22), (120, 24)] {
        let mut app = app();
        let lead = AgentId::from("new-lead");
        add_lead(&mut app, &"director".into(), ProjectHandler::Owner);
        app.open_project_desk();
        app.desk.select(Some(RowId::Lead(lead.clone())));
        paint(&mut app, cols, rows);
        assert!(!app.leader_action_visible(LeaderAction::RenameOverview));

        app.open_project_overview(lead.clone());
        let overview = paint(&mut app, cols, rows);
        assert!(!overview.contains("r rename project"), "{overview}");
        keys(&mut app, "r");
        assert_eq!(app.desk.page(), Some(&Page::Overview(lead.clone())));
        keys(&mut app, " p");
        let menu = paint(&mut app, cols, rows);
        assert!(menu.contains("r  Rename project"), "{menu}");

        // The exact same lead and name can have a newer rename revision.
        app.agents
            .iter_mut()
            .find(|row| row.id == lead)
            .unwrap()
            .lightweight_name_revision = Some(2);
        keys(&mut app, "r");
        assert!(app.leader.is_none());
        assert_eq!(app.desk.page(), Some(&Page::Overview(lead.clone())));
        assert!(app.pending.is_none());

        keys(&mut app, " pr");
        assert_eq!(app.desk.page(), Some(&Page::RenameProject(lead.clone(), 2)));
        let before = paint(&mut app, cols, rows);
        let mut held_r = key(KeyCode::Char('r'));
        held_r.kind = crossterm::event::KeyEventKind::Repeat;
        app.key(held_r);
        assert_eq!(paint(&mut app, cols, rows), before);
        keys(&mut app, "r");
        assert_ne!(paint(&mut app, cols, rows), before, "fresh r should type");
        esc(&mut app);
        keys(&mut app, "%c");
        app.paste("Renamed demo");
        enter(&mut app);
        let Some(Work::DeskWrite(DeskWrite::RenameProject(params))) = &app.pending else {
            panic!("expected a fenced project rename");
        };
        assert_eq!(params.lead_id, lead);
        assert_eq!(params.director_id.0, "director");
        assert_eq!(params.expected_name_revision, 2);
        assert_eq!(params.name, "Renamed demo");
    }
}

#[test]
fn implementation_workspace_requires_explicit_child_navigation() {
    let mut app = app();
    let root = AgentId::from("director");
    let lead = AgentId::from("new-lead");
    add_lead(&mut app, &root, ProjectHandler::Owner);
    let mut worker = row("implementer");
    worker.parent_id = Some(lead.clone());
    worker.workspace_id = Some("isolated".into());
    worker.jj_workspace = Some("isolated".into());
    worker.workspace_creator = Some(worker.id.clone());
    worker.workspace_project_lead = Some(lead.clone());
    worker.project_authority = app.desk_row_agent(&lead).unwrap().project_authority.clone();
    app.agents.push(worker);
    app.desk_open_chat(lead.clone());
    assert_eq!(app.key_workspace_target(), Some(lead.clone()));
    assert!(app.review_workspace(&lead).is_none());
    assert!(
        app.key_integrated_action_available(crate::app::help::LeaderAction::Workspace),
        "can inspect the exact lead's cwd without reviewing a child's checkout"
    );
    assert!(paint(&mut app, 40, 22).contains("Implementation"));
    app.open_project_desk();
    app.open_project_overview(lead.clone());
    let page = paint(&mut app, 40, 22);
    assert!(
        page.contains("implementer")
            && page.contains("ws:isolated")
            && !page.contains("Implementer")
            && !page.contains("see Desk")
            && !page.contains("Hand back"),
        "{page}"
    );
    assert_eq!(app.selected.as_ref(), Some(&lead));
    let worker_id = AgentId::from("implementer");
    app.desk.select(Some(RowId::Chat(worker_id.clone())));
    assert!(!paint(&mut app, 40, 22).contains("Enter worker"));
    enter(&mut app);
    assert_eq!(app.selected.as_ref(), Some(&worker_id));
    assert_eq!(app.key_workspace_target(), Some(worker_id.clone()));
    assert_eq!(app.key_project_target(), Some(lead.clone()));
    assert!(app.key_integrated_action_available(crate::app::help::LeaderAction::Workspace));
    assert_eq!(app.review_workspace(&worker_id), Some("isolated".into()));

    // The same exact isolated child is the workspace target for any lead.
    let lead_row = app.agents.iter_mut().find(|row| row.id == lead).unwrap();
    lead_row.lightweight_name_revision = None;
    assert_eq!(app.key_workspace_target(), Some(worker_id.clone()));
    assert_eq!(app.key_project_target(), Some(lead.clone()));

    // A managed lead's own isolated child is a disposable fork, not the
    // project's original review/workspace target.
    app.agents
        .iter_mut()
        .find(|r| r.id == lead)
        .unwrap()
        .workspace_id = Some("lead-ws".into());
    assert_eq!(app.review_workspace(&worker_id), None);
    assert_eq!(app.desk_implementation_target(), None);
    // Already-recorded self-led implementations remain selectable.
    let worker = app.agents.iter_mut().find(|r| r.id == worker_id).unwrap();
    worker.workspace_project_lead = Some(worker_id.clone());
    assert_eq!(app.review_workspace(&worker_id), Some("isolated".into()));
    assert_eq!(app.desk_implementation_target(), Some(worker_id));
}

#[test]
fn workspace_free_lead_can_start_a_project_topic_on_either_transport() {
    use crate::app::TopicSendRoute;
    use demi_protocol::topics::{
        DirectorTopicsPage, DirectorTopicsParams, ProjectTopic, TopicOrigin,
    };

    for v2 in [false, true] {
        let mut app = app();
        let root = AgentId::from("director");
        let lead = AgentId::from("new-lead");
        add_lead(&mut app, &root, ProjectHandler::Owner);
        app.editor.set_text("General draft stays with General");
        app.set_director_topics_available(v2);
        app.open_project_desk();
        app.open_project_overview(lead.clone());
        let overview = paint(&mut app, 54, 28);
        assert!(
            overview.contains("Demo repo")
                && !overview.contains("lead chat")
                && overview.contains("No workspace"),
            "{overview}"
        );
        keys(&mut app, " p");
        let menu = paint(&mut app, 54, 28);
        assert!(menu.contains("Discuss with director"), "{menu}");
        keys(&mut app, "n");
        if v2 {
            assert!(app.topic_id().is_some());
        } else {
            assert_eq!(app.desk.page(), Some(&Page::NewTopic(lead.clone())));
            app.paste("Project subject");
            enter(&mut app);
            let Some(Work::DeskWrite(DeskWrite::Create(params))) = app.pending.take() else {
                panic!("expected exact v1 topic create");
            };
            assert_eq!(params.scope.lead_id, lead);
            assert_eq!(params.scope.director_id, root);
            app.desk_topic_created(
                params.clone(),
                Ok(ProjectTopic {
                    id: "project-discussion".into(),
                    title: params.title,
                    scope: params.scope,
                }),
            );
            keys(&mut app, "i");
        }
        let topic = app.topic_id().unwrap().clone();
        assert!(!app.topic_read_only());
        app.paste("Project question");
        if v2 {
            enter(&mut app);
            assert!(
                app.pending.is_none(),
                "v2 first send still requires a session guard"
            );
            app.director_topics_loaded(
                DirectorTopicsParams {
                    director_id: root.clone(),
                },
                Ok(DirectorTopicsPage {
                    topics: vec![],
                    session_guard: "exact writer".into(),
                }),
            );
        }
        enter(&mut app);
        let Some(Work::Send(send)) = app.pending.take() else {
            panic!("expected topic send");
        };
        assert_eq!(send.id, root);
        assert_eq!(send.text, "Project question");
        let (route, id, _) = send.topic.unwrap();
        assert_eq!(id, topic);
        match route {
            TopicSendRoute::Legacy(scope) if !v2 => {
                assert_eq!(scope.director_id, root);
                assert_eq!(scope.lead_id, lead);
            }
            TopicSendRoute::Director {
                scope,
                create: Some(start),
            } if v2 => {
                assert_eq!(scope.director_id, root);
                assert_eq!(scope.lead_id, lead);
                assert_eq!(start.origin, TopicOrigin::Project { lead_id: lead });
                assert_eq!(start.session_guard, "exact writer");
            }
            _ => panic!("wrong topic transport"),
        }
        assert_eq!(
            app.drafts[&root].editor.text(),
            "General draft stays with General"
        );
    }
}

#[test]
fn attach_targets_the_exact_workspace_free_pi_lead_under_either_handler() {
    use crate::app::HostAction;

    for handler in [ProjectHandler::Director, ProjectHandler::Owner] {
        let mut app = app();
        let lead = AgentId::from("new-lead");
        add_lead(&mut app, &"director".into(), handler);
        app.desk_open_chat(lead.clone());
        app.editor.set_text("Keep the lead draft");
        keys(&mut app, " a");
        let menu = paint(&mut app, 54, 28);
        assert!(menu.contains("Attach"), "{menu}");
        keys(&mut app, "a");
        assert!(matches!(
            app.action.as_ref().and_then(|action| action.request.as_ref()),
            Some(HostAction::Attach(id)) if id == &lead
        ));
        assert_eq!(app.editor.text(), "Keep the lead draft");
    }
}

#[test]
fn lightweight_lead_uses_the_catalog_and_retains_fenced_absolute_prompt_send() {
    let mut app = app();
    let root = AgentId::from("director");
    let lead = AgentId::from("new-lead");
    add_lead(&mut app, &root, ProjectHandler::Owner);
    app.desk_open_chat(lead.clone());
    assert!(app.commands_due);
    app.focus_input();
    keys(&mut app, "/home/owner/repo is the source");
    paint(&mut app, 54, 28);
    enter(&mut app);
    assert!(app.pending.is_none() && app.popup.deferred_slash.is_some());
    app.complete(crate::worker::Completion::Commands {
        id: lead.clone(),
        result: Ok(Vec::new()),
    });
    // The Send fence is still the one the owner saw at Enter.
    let Some(Work::Send(send)) = app.pending.take() else {
        panic!("ordinary fenced send expected");
    };
    assert_eq!(send.id, lead);
    assert_eq!(send.text, "/home/owner/repo is the source");
    assert!(send.authority.is_some() && send.topic.is_none());
}

#[test]
fn owner_controls_and_completion_use_the_exact_planning_lead_under_either_handler() {
    use demi_protocol::control::{AgentCommand, CommandAction, CommandSource};
    use demi_protocol::panel::{PanelCall, PanelOp};

    for handler in [ProjectHandler::Director, ProjectHandler::Owner] {
        let mut app = app();
        let root = AgentId::from("director");
        let lead = AgentId::from("new-lead");
        add_lead(&mut app, &root, handler);
        app.desk_open_chat(lead.clone());
        app.focus_input();

        keys(&mut app, "@fixture");
        assert!(
            app.at_query().is_some(),
            "paths must not be gated by profile"
        );
        app.editor.set_text("/com");
        app.key(key(KeyCode::Tab));
        app.complete(crate::worker::Completion::Commands {
            id: lead.clone(),
            result: Ok(vec![AgentCommand {
                name: "compact".into(),
                description: None,
                action: CommandAction::Compact,
                source: CommandSource::Builtin,
            }]),
        });
        assert!(app.pending.is_none());
        let view = paint(&mut app, 54, 28);
        assert!(view.contains("/compact"), "{view}");
        enter(&mut app);
        assert!(matches!(app.pending.take(), Some(Work::Compact { id, .. }) if id == lead));

        // The real native /mcp route does not depend on the Send fence or
        // on a previously discovered provider/extension name.
        app.editor.set_text("/mcp");
        enter(&mut app);
        assert!(matches!(
            app.panel_work(),
            Some(Work::Panel { call: PanelCall { agent_id, op: PanelOp::Catalog }, .. })
                if agent_id == lead
        ));
        assert!(app.pending.is_none());
        assert_eq!(app.selected.as_ref(), Some(&lead));
        assert_eq!(app.editor.text(), "/mcp");
    }
}

#[test]
fn quit_review_warns_before_losing_a_pending_start_check() {
    let mut app = app();
    keys(&mut app, " n");
    let (_, key) = create(&mut app, "Pending project");
    assert_eq!(
        app.exit_project_create_checks(),
        vec![(key.director_id, key.operation_id)]
    );
    app.request_quit();
    for (w, h) in [(40, 22), (54, 28)] {
        let view = paint(&mut app, w, h);
        assert!(
            view.contains("Quit Demi?") && view.contains("Local project start checks lost"),
            "{view}"
        );
    }
}

fn alt_up(app: &mut App) {
    app.key(KeyEvent::new(
        KeyCode::Up,
        crossterm::event::KeyModifiers::ALT,
    ));
}

fn dormant_lead(app: &mut App, marker: &str) -> AgentId {
    add_lead(app, &"director".into(), ProjectHandler::Owner);
    let lead = AgentId::from("new-lead");
    let row = app.agents.iter_mut().find(|row| row.id == lead).unwrap();
    row.lifecycle = Lifecycle::Failed {
        message: "No writer started".into(),
    };
    row.held = 1;
    row.held_recovery = Some(marker.into());
    app.desk_open_chat(lead.clone());
    lead
}

#[test]
fn dormant_held_prompt_recovers_into_only_its_exact_draft_at_phone_sizes() {
    use demi_protocol::daemon::InterruptResult;
    for (cols, rows) in [(40, 22), (54, 28)] {
        let mut app = app();
        let lead = dormant_lead(&mut app, "batch-one");
        app.editor.set_text("My existing lead draft");
        let view = paint(&mut app, cols, rows);
        assert!(view.contains("Alt+↑ recover text only"), "{view}");
        alt_up(&mut app);
        let Some(Work::RecoverHeld(params)) = app.pending.take() else {
            panic!("expected guarded dormant recovery, not dequeue")
        };
        assert_eq!(params.id, lead);
        assert_eq!(params.authority.lead_id, lead);
        assert_eq!(params.authority.revision, 1);
        assert_eq!(params.expected_held_recovery, "batch-one");
        assert!(app.recover_held_dispatchable(&params));
        app.desk_open_chat("director".into());
        app.editor.set_text("Keep General untouched");
        app.recover_held_done(
            params,
            Ok(InterruptResult {
                cleared: vec!["  Original  ".into()],
                ..InterruptResult::default()
            }),
        );
        assert_eq!(app.editor.text(), "Keep General untouched");
        assert_eq!(
            app.drafts.get(&lead).unwrap().editor.text(),
            "  Original  \n\nMy existing lead draft"
        );
        assert!(app.pending.is_none());
    }
}

fn recovered_files(text: &[&str]) -> demi_protocol::daemon::InterruptResult {
    demi_protocol::daemon::InterruptResult {
        cleared: text.iter().map(|s| (*s).into()).collect(),
        held_queue_warning: Some("Re-attach files before sending.".into()),
        ..Default::default()
    }
}

#[test]
fn file_recovery_is_read_only_even_with_held_enter_in_insert() {
    for (cols, rows, caption, draft) in [
        (40, 22, None, ""),
        (40, 22, Some("Original caption"), ""),
        (54, 28, Some("/tmp/image"), "Keep this draft"),
        (120, 24, None, "Keep this draft"),
    ] {
        let mut app = app();
        let lead = dormant_lead(&mut app, "with-files");
        if caption.is_some() {
            let row = app.agents.iter_mut().find(|r| r.id == lead).unwrap();
            row.lifecycle = Lifecycle::Parked { auto: None };
        }
        app.focus_input();
        app.editor.set_text(draft);
        let view = paint(&mut app, cols, rows);
        assert!(view.contains("Alt+↑ recover text only"), "{view}");
        alt_up(&mut app);
        let Some(Work::RecoverHeld(params)) = app.pending.take() else {
            panic!("expected dormant recovery")
        };
        app.recover_held_done(params, Ok(recovered_files(caption.as_slice())));
        for _ in 0..8 {
            enter(&mut app); // legacy terminals report fresh presses, even before paint
        }
        app.key(KeyEvent {
            kind: KeyEventKind::Repeat,
            ..key(KeyCode::Enter)
        });
        let view = paint(&mut app, cols, rows);
        assert!(app.input_owner() == InputOwner::Message, "{view}");
        for expected in [
            "Read-only · not sent",
            "Draft unchanged",
            "Re-attach files",
            "Space a r",
            "Once running",
            caption.unwrap_or("No caption to recover"),
        ] {
            assert!(view.contains(expected), "{view}");
        }
        esc(&mut app);
        assert!(app.composer_owns_input());
        assert_eq!(app.editor.text(), draft);
        assert!(app.pending.is_none());

        // After the held batch is gone the advertised Resume chord targets
        // this lead without submitting a prompt or disturbing its draft.
        let row = app.agents.iter_mut().find(|r| r.id == lead).unwrap();
        row.held = 0;
        row.held_recovery = None;
        app.link.lists_due = false;
        esc(&mut app);
        keys(&mut app, " ar");
        assert!(matches!(app.pending, Some(Work::Resume(plan)) if plan.id() == &lead));
        assert_eq!(app.editor.text(), draft);
    }
}

#[test]
fn checked_file_recovery_keeps_followups_without_taking_over_another_chat() {
    for navigate in [false, true] {
        let mut app = app();
        let lead = dormant_lead(&mut app, "files");
        let params = held_params(&lead, "files");
        app.editor.set_text("Keep the lead draft");
        app.recover_held_done(
            params.clone(),
            Err(OperationError::Unconfirmed("Lost reply".into())),
        );
        app.link.lists_due = false;
        app.open_project_desk();
        app.open_project_overview(lead.clone());
        assert!(app.start_held_status_check(params.clone(), false));
        let read = read_status(&mut app, &params, false);
        if navigate {
            app.desk_open_chat("director".into());
            app.editor.set_text("Keep General");
        }
        app.desk_read_done(
            read,
            Ok(DeskReadResult::HeldRecoveryStatus(Some(recovered_files(
                &["The caption", "Later input"],
            )))),
        );
        assert!(app.exit_held_recovery_checks().is_empty());
        if navigate {
            assert!(app.input_owner() == InputOwner::Pane);
            assert_eq!(app.editor.text(), "Keep General");
            assert_eq!(app.drafts[&lead].editor.text(), "Keep the lead draft");
            assert!(!paint(&mut app, 40, 22).contains("The caption"));
            app.open_issues();
        } else {
            assert_eq!(app.editor.text(), "Keep the lead draft");
            assert!(app.input_owner() == InputOwner::Message);
        }
        let view = paint(&mut app, 120, 40);
        assert!(
            view.contains("The caption") && view.contains("Later input"),
            "{view}"
        );
        assert!(view.contains("Space a r"), "{view}");
        assert!(app.pending.is_none());
    }
}

#[test]
fn recovery_and_native_dequeue_never_cross_when_lifecycle_or_batch_drifts() {
    use demi_protocol::event::QueuedMessage;
    let mut app = app();
    let lead = dormant_lead(&mut app, "old batch");
    paint(&mut app, 40, 22);
    let row = app.agents.iter_mut().find(|row| row.id == lead).unwrap();
    row.lifecycle = Lifecycle::Running;
    row.held_recovery = None;
    row.queued.push(QueuedMessage {
        text: "Live queued".into(),
        follow_up: false,
        origin: None,
    });
    alt_up(&mut app); // previous painted dormant path may not dequeue
    assert!(app.pending.is_none());
    assert!(!paint(&mut app, 40, 22).contains("Alt+↑ recover"));
    alt_up(&mut app); // native, in the freshly painted live context
    assert!(matches!(app.pending.take(), Some(Work::Dequeue(id)) if id == lead));
    let row = app.agents.iter_mut().find(|row| row.id == lead).unwrap();
    row.lifecycle = Lifecycle::Failed {
        message: "Writer ended".into(),
    };
    assert!(
        !app.native_dequeue_dispatchable(&lead),
        "stopped writer, before recovery marker"
    );
    let row = app.agents.iter_mut().find(|row| row.id == lead).unwrap();
    row.held_recovery = Some("new batch".into());
    row.lightweight_name_revision = None;
    assert!(!app.native_dequeue_dispatchable(&lead));
    alt_up(&mut app); // no dormant intent painted yet
    assert!(app.pending.is_none());
    paint(&mut app, 40, 22);
    alt_up(&mut app);
    let Some(Work::RecoverHeld(params)) = app.pending.take() else {
        panic!("expected fenced recovery")
    };
    app.agents
        .iter_mut()
        .find(|row| row.id == lead)
        .unwrap()
        .held_recovery = Some("changed batch".into());
    assert!(!app.recover_held_dispatchable(&params));
}

#[test]
fn held_and_native_recovery_refuse_stale_or_disconnected_feed() {
    use crate::worker::Feed;
    use demi_protocol::daemon::Notification;

    for lagged in [false, true] {
        for dormant in [false, true] {
            let mut app = app();
            let lead = dormant_lead(&mut app, "batch");
            let check = if dormant {
                paint(&mut app, 40, 22);
                alt_up(&mut app);
                let Some(Work::RecoverHeld(params)) = app.pending.take() else {
                    panic!("expected exact held recovery");
                };
                Some(params)
            } else {
                let row = app.agents.iter_mut().find(|row| row.id == lead).unwrap();
                row.lifecycle = Lifecycle::Running;
                row.held_recovery = None;
                None
            };
            let dispatchable = |app: &mut App| match &check {
                Some(params) => app.recover_held_dispatchable(params),
                None => app.native_dequeue_dispatchable(&lead),
            };
            assert!(dispatchable(&mut app));
            app.link.snapshot_inflight = true;
            assert!(!dispatchable(&mut app));
            app.link.snapshot_inflight = false;

            let (tx, rx) = std::sync::mpsc::channel();
            app.link.feed = Some(rx);
            tx.send(if lagged {
                Feed::Note(Notification::Lagged)
            } else {
                Feed::Closed("test disconnect".into())
            })
            .unwrap();
            assert!(!dispatchable(&mut app));
            assert!(app.pending.is_none());
        }
    }
}

#[test]
fn recovery_revalidates_exact_scope_and_authority_and_retains_a_refused_batch() {
    let mut app = app();
    let lead = dormant_lead(&mut app, "batch");
    paint(&mut app, 40, 22);
    alt_up(&mut app);
    let Some(Work::RecoverHeld(params)) = app.pending.take() else {
        panic!("expected fenced recovery")
    };
    app.desk_open_chat("director".into());
    app.agents
        .iter_mut()
        .find(|row| row.id.0 == "director")
        .unwrap()
        .queued
        .push(demi_protocol::event::QueuedMessage {
            text: "Unrelated native queue".into(),
            follow_up: false,
            origin: None,
        });
    alt_up(&mut app); // Old painted target cannot turn into a native dequeue elsewhere.
    assert!(app.pending.is_none());
    assert!(!app.recover_held_dispatchable(&params));
    app.desk_open_chat(lead.clone());
    let row = app.agents.iter_mut().find(|row| row.id == lead).unwrap();
    let authority = row.project_authority.as_mut().unwrap();
    authority.revision += 1;
    assert!(!app.recover_held_dispatchable(&params));
    app.recover_held_done(
        params,
        Err(OperationError::Refused("Authority changed".into())),
    );
    assert!(app.editor.text().is_empty());
    assert_eq!(app.issue_origins().count(), 0);
    let row = app.agents.iter_mut().find(|row| row.id == lead).unwrap();
    assert_eq!(row.held, 1);
    row.project_authority.as_mut().unwrap().handler = ProjectHandler::Director;
    assert!(!paint(&mut app, 40, 22).contains("Alt+↑ recover"));
    alt_up(&mut app);
    assert!(app.pending.is_none());
}

#[test]
fn uncertain_recovery_cannot_retry_the_same_batch_or_invent_a_draft() {
    let mut app = app();
    let lead = dormant_lead(&mut app, "uncertain batch");
    paint(&mut app, 40, 22);
    alt_up(&mut app);
    let Some(Work::RecoverHeld(params)) = app.pending.take() else {
        panic!("expected fenced recovery")
    };
    app.recover_held_done(
        params,
        Err(OperationError::Unconfirmed("Lost reply".into())),
    );
    app.link.lists_due = false; // even the same observable batch may not be retried
    assert!(!paint(&mut app, 40, 22).contains("Alt+↑ recover"));
    alt_up(&mut app);
    assert!(app.pending.is_none() && app.editor.text().is_empty());
    assert_eq!(app.issue_origins().count(), 1);
    app.agents
        .iter_mut()
        .find(|row| row.id == lead)
        .unwrap()
        .held_recovery = Some("a separate batch".into());
    paint(&mut app, 40, 22);
    alt_up(&mut app);
    assert!(
        matches!(app.pending.take(), Some(Work::RecoverHeld(p)) if p.expected_held_recovery == "a separate batch")
    );
}

fn held_params(lead: &AgentId, marker: &str) -> demi_protocol::project::ProjectRecoverHeldParams {
    demi_protocol::project::ProjectRecoverHeldParams {
        id: lead.clone(),
        authority: demi_protocol::authority::AuthorityFence {
            lead_id: lead.clone(),
            revision: 1,
        },
        expected_held_recovery: marker.into(),
    }
}

fn held_receipt(text: &str) -> demi_protocol::daemon::InterruptResult {
    demi_protocol::daemon::InterruptResult {
        cleared: vec![text.into()],
        ..Default::default()
    }
}

fn read_status(
    app: &mut App,
    expected: &demi_protocol::project::ProjectRecoverHeldParams,
    historical: bool,
) -> DeskRead {
    let Some(Work::DeskRead(read @ DeskRead::HeldRecoveryStatus { .. })) = app.pending.take()
    else {
        panic!("expect a read-only recovery check, never consume")
    };
    assert!(
        matches!(&read, DeskRead::HeldRecoveryStatus { params, historical: h } if params == expected && *h == historical)
    );
    read
}

#[test]
fn uncertain_recovery_reads_exact_historic_fence_then_settles_only_once() {
    let mut app = app();
    let lead = dormant_lead(&mut app, "old batch");
    let params = held_params(&lead, "old batch");
    app.editor.set_text("Keep the lead draft");
    app.recover_held_done(
        params.clone(),
        Err(OperationError::Unconfirmed("Lost reply".into())),
    );
    let another = held_params(&lead, "separate batch");
    app.recover_held_done(
        another.clone(),
        Err(OperationError::Unconfirmed("Another missing reply".into())),
    );
    let row = app.agents.iter_mut().find(|row| row.id == lead).unwrap();
    row.lifecycle = Lifecycle::Running;
    row.held = 0;
    row.held_recovery = None;
    row.project_authority.as_mut().unwrap().revision += 1;
    row.last_held_recovery = Some(params.clone());
    app.link.lists_due = false; // current snapshot with no old live marker
    app.open_project_desk();
    app.open_project_overview(lead.clone());
    app.desk
        .select(Some(RowId::HeldRecovery(params.clone(), false)));
    let view = paint(&mut app, 40, 22);
    assert!(
        view.contains("Check held recovery")
            && view.contains("Check #1")
            && view.contains("Check #2")
            && !view.contains("Recovered input"),
        "{view}"
    );
    app.open_issues();
    let view = paint(&mut app, 40, 22);
    assert!(
        view.contains("Check #1") && view.contains("Held batch: old batch"),
        "{view}"
    );
    esc(&mut app);
    paint(&mut app, 40, 22);
    enter(&mut app);
    let read = read_status(&mut app, &params, false);
    app.desk_read_done(read, Ok(DeskReadResult::HeldRecoveryStatus(None)));
    assert!(paint(&mut app, 40, 22).contains("Still unknown"));
    assert_eq!(app.editor.text(), "Keep the lead draft");
    assert_eq!(app.issue_origins().count(), 2);
    assert!(app.pending.is_none());
    enter(&mut app); // deliberate read-only recheck is allowed
    let read = read_status(&mut app, &params, false);
    app.desk_open_chat("director".into());
    app.editor.set_text("Unrelated text");
    app.desk_read_done(
        read.clone(),
        Ok(DeskReadResult::HeldRecoveryStatus(Some(held_receipt(
            "Exact old input",
        )))),
    );
    app.desk_read_done(
        read,
        Ok(DeskReadResult::HeldRecoveryStatus(Some(held_receipt(
            "Must not restore twice",
        )))),
    );
    assert_eq!(app.selected, Some("director".into()));
    assert_eq!(app.editor.text(), "Unrelated text");
    assert_eq!(
        app.drafts.get(&lead).unwrap().editor.text(),
        "Exact old input\n\nKeep the lead draft"
    );
    assert_eq!(app.issue_origins().count(), 1);
    assert_eq!(app.exit_held_recovery_checks(), vec![another]);
    assert!(app.pending.is_none());
}

#[test]
fn latest_confirmed_recovery_is_readable_after_restart_but_never_reinserted() {
    let mut app = app();
    let lead = AgentId::from("new-lead");
    add_lead(&mut app, &"director".into(), ProjectHandler::Director);
    let params = held_params(&lead, "last batch");
    app.agents
        .iter_mut()
        .find(|row| row.id == lead)
        .unwrap()
        .last_held_recovery = Some(params.clone());
    app.editor.set_text("Unchanged draft");
    app.open_project_desk();
    app.open_project_overview(lead.clone());
    app.desk
        .select(Some(RowId::HeldRecovery(params.clone(), true)));
    let view = paint(&mut app, 40, 22);
    assert!(
        view.contains("Recovered input") && view.contains("Read only"),
        "{view}"
    );
    enter(&mut app);
    let read = read_status(&mut app, &params, true);
    app.desk_read_done(
        read,
        Ok(DeskReadResult::HeldRecoveryStatus(Some(held_receipt(
            "History not a draft",
        )))),
    );
    let view = paint(&mut app, 40, 22);
    assert!(view.contains("Historical read-only copy"), "{view}");
    assert_eq!(app.editor.text(), "Unchanged draft");
    assert!(!app.drafts.contains_key(&lead));
    esc(&mut app);
    paint(&mut app, 40, 22);
    enter(&mut app);
    let read = read_status(&mut app, &params, true);
    app.close_desk();
    app.open_project_desk();
    app.open_project_overview(lead.clone());
    app.desk_read_done(
        read,
        Ok(DeskReadResult::HeldRecoveryStatus(Some(held_receipt(
            "No unexpected popup",
        )))),
    );
    assert!(app.input_owner() == InputOwner::Desk);
    assert_eq!(app.editor.text(), "Unchanged draft");
    assert!(app.pending.is_none());
}

#[test]
fn pending_check_does_not_hide_another_exact_historical_receipt() {
    let mut app = app();
    let lead = dormant_lead(&mut app, "pending B");
    let pending = held_params(&lead, "pending B");
    let historical = held_params(&lead, "committed A");
    app.recover_held_done(
        pending.clone(),
        Err(OperationError::Unconfirmed("Lost reply".into())),
    );
    app.agents
        .iter_mut()
        .find(|row| row.id == lead)
        .unwrap()
        .last_held_recovery = Some(historical.clone());
    app.link.lists_due = false;
    app.open_project_desk();
    app.open_project_overview(lead.clone());
    app.desk
        .select(Some(RowId::HeldRecovery(historical.clone(), true)));
    let view = paint(&mut app, 40, 22);
    assert!(
        view.contains("Recovered input") && view.contains("Check held recovery"),
        "{view}"
    );
    enter(&mut app);
    let read = read_status(&mut app, &historical, true);
    app.desk_read_done(
        read,
        Ok(DeskReadResult::HeldRecoveryStatus(Some(held_receipt(
            "Separate recovery",
        )))),
    );
    let view = paint(&mut app, 40, 22);
    assert!(view.contains("Separate recovery"), "{view}");
    assert!(app.editor.text().is_empty());
    assert_eq!(app.exit_held_recovery_checks(), vec![pending]);
}

#[test]
fn quit_explains_local_held_checks_and_durable_latest_recovery() {
    let mut app = app();
    let lead = dormant_lead(&mut app, "in flight");
    app.held_recovery.in_flight = Some(held_params(&lead, "in flight"));
    app.request_quit();
    let view = paint(&mut app, 40, 22);
    assert!(
        view.contains("Local held recovery checks lost")
            && view.contains("If committed: see lead Overview"),
        "{view}"
    );
    let notice = app.exit_notice().unwrap();
    assert!(
        notice.contains("in flight")
            && notice.contains("open Recovered input")
            && notice.contains("without changing the draft")
    );
}

#[test]
fn historical_director_scope_opens_read_only_even_if_display_linked() {
    use demi_protocol::topics::{
        DirectorTopic, DirectorTopicsPage, DirectorTopicsParams, TopicOrigin, TopicScopeV2,
    };
    let mut app = app();
    let root = AgentId::from("director");
    app.set_director_topics_available(true);
    let id = TopicId::from("old-discussion");
    let (_feed, target) = super::tests::attach_in_general(&mut app);
    let general = "Keep this General draft";
    app.editor.set_text(general);
    app.agents
        .iter_mut()
        .find(|row| row.id.0 == "lead-a")
        .unwrap()
        .lightweight_name_revision = Some(1);
    app.director_topics_loaded(
        DirectorTopicsParams {
            director_id: root.clone(),
        },
        Ok(DirectorTopicsPage {
            topics: vec![DirectorTopic {
                id: id.clone(),
                director_id: root.clone(),
                title: "Old notes".into(),
                origin: TopicOrigin::Director,
                linked_lead_id: Some("lead-a".into()),
            }],
            session_guard: "unrelated writer".into(),
        }),
    );
    assert!(app.open_topic_link_v2(
        &TopicScopeV2 {
            director_id: root,
            lead_id: None
        },
        &id
    ));
    let page = paint(&mut app, 40, 22);
    assert!(
        page.contains("Old notes") && page.contains("Read only"),
        "{page}"
    );
    assert!(app.live_composer_address().is_none());
    assert!(app.current_prompt_scope().is_none());
    assert!(app.attachment_import_target().is_none());
    assert!(app.current_attachment_refs().is_empty());
    assert!(app.has_attachment_draft_identity(&target.draft));
    assert!(!page.contains("general-only.png"));
    assert!(app.interrupt_target().is_none());
    assert!(!app.request_catalog());
    keys(&mut app, "i");
    app.paste("Cannot send this");
    app.key(KeyEvent::new(
        KeyCode::Char('c'),
        crossterm::event::KeyModifiers::CONTROL,
    ));
    enter(&mut app);
    assert_eq!(app.focus, Focus::Transcript);
    assert!(app.pending.is_none());
    assert!(app.editor.text().is_empty());
    assert_eq!(
        app.drafts[&AgentId::from("director")].editor.text(),
        general
    );

    keys(&mut app, " wj");
    paint(&mut app, 54, 28);
    enter(&mut app);
    assert!(paint(&mut app, 54, 28).contains("lead-a / Overview"));
    keys(&mut app, " p");
    let menu = paint(&mut app, 54, 28);
    assert!(
        menu.contains("Space p · Project") && menu.contains("Look at lead"),
        "{menu}"
    );
    esc(&mut app);
    esc(&mut app);
    esc(&mut app);
    assert!(app.topic_read_only());
    assert_eq!(app.topic_id(), Some(&id));
    assert!(app.pending.is_none());
}

#[test]
fn overview_keeps_a_local_discussion_draft_visible_when_loading_fails() {
    let mut app = app();
    app.set_director_topics_available(true);
    app.open_project_desk();
    app.open_project_overview("lead-a".into());
    app.new_project_topic();
    app.paste("Held text");
    let topic = app.topic_id().cloned();
    esc(&mut app);
    esc(&mut app);
    esc(&mut app);
    assert!(app.project_overview());
    app.director_topics_loaded(
        demi_protocol::topics::DirectorTopicsParams {
            director_id: "director".into(),
        },
        Err("Unavailable".into()),
    );
    let view = paint(&mut app, 40, 22);
    assert!(
        view.contains("draft held") && view.contains("unavailable"),
        "{view}"
    );
    keys(&mut app, " pn");
    assert_eq!(app.topic_id(), topic.as_ref());
    assert_eq!(app.editor.text(), "Held text");
    assert!(app.pending.is_none());
}
