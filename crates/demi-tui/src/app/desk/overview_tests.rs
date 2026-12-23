use super::tests::{key, paint, populated};
use super::*;
use crate::app::{Snapshot, test_support::row};
use crate::worker::Completion;
use demi_protocol::agent::{Diffstat, RunStatus, SettledTurnSummary, StopReason};
use demi_protocol::delivery::TurnStatus;
use ratatui::{Terminal, backend::TestBackend};

fn paint_overview_page(app: &mut App, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|frame| app.draw_project_desk(frame, frame.area(), false))
        .unwrap();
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

#[test]
fn overview_distinguishes_a_workspace_plan_from_an_active_checkout() {
    let mut worker = row("worker");
    worker.workspace_id = Some("planned-id".into());
    worker.workspace_creator = Some(worker.id.clone());
    worker.status = RunStatus::Starting;
    for (state, label) in [
        (Lifecycle::Queued, "ws:planned"),
        (Lifecycle::Starting, "ws:pending"),
        (Lifecycle::Running, "ws:pending"),
        (
            Lifecycle::Failed {
                message: "add failed".into(),
            },
            "ws:inactive",
        ),
    ] {
        worker.lifecycle = state;
        assert_eq!(
            super::super::workspace_header_label(&worker).as_deref(),
            Some(label)
        );
    }
    worker.jj_workspace = Some("demi-worker".into());
    assert_eq!(
        super::super::workspace_header_label(&worker).as_deref(),
        Some("ws:demi-worker@")
    );
    assert_eq!(
        super::super::chat_details::session_status(&worker),
        "failed"
    );
}

#[test]
fn overview_chat_scope_and_identity_do_not_depend_on_placement_kind_or_handler() {
    for lightweight in [false, true] {
        for handler in [ProjectHandler::Director, ProjectHandler::Owner] {
            let mut app = populated();
            let lead: AgentId = "lead-a".into();
            let root: AgentId = "director".into();
            let mut agents = app.agents.clone();
            agents[1].lightweight_name_revision = lightweight.then_some(2);
            agents[1].project_authority = Some(ProjectAuthority {
                lead_id: lead.clone(),
                director_id: root.clone(),
                revision: 1,
                handler,
            });
            agents[3].name = "Duplicate worker with a deliberately long name".to_owned();
            agents[3].cwd = "/checkout/unbound".into();
            agents[3].lifecycle = Lifecycle::Stopped(StopReason::User);
            agents[3].held = 2;
            agents[3].last_settled_turn = Some(SettledTurnSummary {
                turn: 3,
                status: TurnStatus::Done,
                report_outcome: None,
            });
            let mut isolated = row("isolated");
            isolated.parent_id = Some(lead.clone());
            isolated.workspace_id = Some("isolated-ws".into());
            isolated.jj_workspace = Some("demi-compatibility-reviewer-1-7tsazr".to_owned());
            isolated.workspace_base = Some("base".to_owned());
            isolated.diffstat = Some(Diffstat {
                files: 1,
                added: 22,
                removed: 3,
            });
            isolated.workspace_creator = Some(isolated.id.clone());
            isolated.workspace_project_lead = Some(isolated.id.clone());
            isolated.status = RunStatus::Thinking;
            let mut shared = row("shared");
            shared.name = agents[3].name.clone();
            shared.parent_id = Some(lead.clone());
            shared.workspace_id = Some("lead-ws".into());
            shared.workspace_creator = Some(lead.clone());
            shared.workspace_project_lead = Some(lead.clone());
            let mut joined = row("joined");
            joined.parent_id = Some(lead.clone());
            joined.workspace_id = isolated.workspace_id.clone();
            joined.jj_workspace = isolated.jj_workspace.clone();
            joined.workspace_creator = Some(isolated.id.clone());
            joined.workspace_project_lead = Some(isolated.id.clone());
            joined.workspace_base = isolated.workspace_base.clone();
            joined.diffstat = isolated.diffstat;
            joined.held = 4;
            let mut nested = row("nested");
            nested.parent_id = Some(joined.id.clone());
            let mut other = row("other-worker");
            other.parent_id = Some("lead-b".into());
            let mut not_a_worker = row("nonworker");
            not_a_worker.role = Role::Director;
            not_a_worker.parent_id = Some(lead.clone());
            agents.extend([isolated, shared, joined, nested, other, not_a_worker]);
            app.complete(Completion::Snapshot(Ok(Snapshot {
                agents,
                primary_director_id: Some(root.clone()),
                project_authority_available: true,
                ..Snapshot::default()
            })));

            app.open_project_desk();
            app.open_project_overview(lead.clone());
            let view = paint(&mut app, 40, 22);
            let expected = ["lead-a", "worker", "shared", "isolated", "joined"];
            let rows = app.desk_rows();
            assert_eq!(rows.len(), expected.len());
            for (row, id) in rows.iter().zip(expected) {
                assert_eq!(row.id, RowId::Chat(id.into()));
            }
            assert!(
                view.contains(match handler {
                    ProjectHandler::Director => "Project · director handling",
                    ProjectHandler::Owner => "Project · You handling",
                }),
                "{view}"
            );
            assert!(rows[1].subtitle.contains("2 held · /checkout/unbound"));
            assert!(!rows[1].subtitle.contains("Last turn #3: done"));
            assert!(!rows[0].title.contains("lead chat"));
            assert_eq!(rows[1].right, "stopped");
            assert!(rows[2].subtitle.contains("ws:lead-ws"));
            assert!(rows[3].subtitle.contains("7tsazr@"));
            assert!(rows[3].subtitle.contains("1 changed file"));
            assert_eq!(rows[3].right, "thinking");
            assert!(rows[4].subtitle.starts_with("4 held · ws:…"));
            assert!(rows[4].subtitle.ends_with("7tsazr@"));
            assert!(!rows[4].subtitle.contains("changed file"));
            let tags = ["worker", "shared"]
                .map(|name| app.chat_header.tags.get(&name.into()).unwrap().to_owned());
            assert_ne!(tags[0], tags[1]);
            for tag in tags {
                assert!(view.contains(&tag), "{tag}: {view}");
            }
            assert_eq!(app.desk.selected(), Some(&RowId::Chat(lead.clone())));
            assert_eq!(app.selected.as_ref(), Some(&root));
        }
    }
}

#[test]
fn overview_places_workspace_inline_only_when_it_does_not_shorten_the_chat_name() {
    let mut app = populated();
    app.agents[1].name = "Atlas".into();
    app.agents[1].jj_workspace = Some("short".into());
    app.open_project_desk();
    app.open_project_overview("lead-a".into());
    let view = paint(&mut app, 54, 28);
    let row = app
        .desk_rows()
        .into_iter()
        .find(|row| row.id == RowId::Chat("lead-a".into()))
        .unwrap();
    assert_eq!(row.title, "Atlas · ws:short@");
    assert!(!row.subtitle.contains("ws:"), "{}", row.subtitle);
    let line = view
        .lines()
        .nth(
            app.desk
                .hits
                .iter()
                .find(|hit| hit.action == Action::Row(RowId::Chat("lead-a".into())))
                .unwrap()
                .area
                .y as usize,
        )
        .unwrap();
    assert!(
        line.contains("Atlas · ws:short@") && line.contains("Idle"),
        "{line}"
    );

    let mut narrow = populated();
    narrow.agents[1].name = "Atlas".into();
    narrow.agents[1].jj_workspace = Some("demi-long-managed-workspace-name".into());
    narrow.link.lists_due = true;
    narrow.open_project_desk();
    narrow.open_project_overview("lead-a".into());
    let view = paint(&mut narrow, 40, 22);
    let row = narrow
        .desk_rows()
        .into_iter()
        .find(|row| row.id == RowId::Chat("lead-a".into()))
        .unwrap();
    assert_eq!(row.title, "Atlas");
    assert!(row.subtitle.contains("ws:"), "{}", row.subtitle);
    assert!(
        view.contains("Status unknown") && view.contains("ws:"),
        "{view}"
    );
    assert_eq!(view.matches("ws:").count(), 1, "{view}");
}

#[test]
fn overview_mixed_rows_scroll_without_blank_gaps_or_painting_past_the_pane() {
    let mut app = populated();
    let lead: AgentId = "lead-a".into();
    app.agents[1].name = "Atlas".into();
    for index in 0..8 {
        let mut worker = row(&format!("worker-{index}"));
        worker.parent_id = Some(lead.clone());
        if index % 2 == 0 {
            worker.held = 1;
        }
        app.agents.push(worker);
    }
    app.open_project_desk();
    app.open_project_overview(lead.clone());
    let view = paint(&mut app, 40, 12);
    assert!(view.contains("Atlas / Overview"), "{view}");
    let rows = app.desk_rows();
    for pair in app.desk.hits.windows(2) {
        let (Action::Row(left), Action::Row(_)) = (&pair[0].action, &pair[1].action) else {
            continue;
        };
        let Some(previous) = rows.iter().find(|row| &row.id == left) else {
            continue;
        };
        if previous.subtitle.is_empty() {
            assert_eq!(pair[1].area.y, pair[0].area.y + 1, "{view}");
        }
    }
    let target = RowId::Chat("worker-7".into());
    app.desk.select(Some(target.clone()));
    let view = paint(&mut app, 40, 12);
    assert!(app.desk.scroll > 0, "{view}");
    assert!(app.desk.selection_visible, "{view}");
    let hit = app
        .desk
        .hits
        .iter()
        .find(|hit| hit.action == Action::Row(target.clone()))
        .unwrap();
    assert!(hit.area.height > 0 && hit.area.bottom() <= app.desk.pane.bottom());
    assert!(app.desk.pane.bottom() <= 12);
    assert!(view.contains("Atlas / Overview"), "{view}");
}

#[test]
fn overview_keeps_exceptional_last_turn_cues_without_turn_number_details() {
    for (status, cue) in [
        (TurnStatus::Error, "Last turn failed"),
        (TurnStatus::Aborted, "Last turn aborted"),
        (TurnStatus::Interrupted, "Last: interrupted"),
        (TurnStatus::RateLimited, "Last: rate limited"),
    ] {
        let mut app = populated();
        app.agents[3].lifecycle = Lifecycle::Parked { auto: None };
        app.agents[3].last_settled_turn = Some(SettledTurnSummary {
            turn: 17,
            status,
            report_outcome: None,
        });
        app.open_project_desk();
        app.open_project_overview("lead-a".into());
        let view = paint(&mut app, 40, 22);
        let worker = app
            .desk_rows()
            .into_iter()
            .find(|row| row.id == RowId::Chat("worker".into()))
            .unwrap();
        assert_eq!(worker.right, "parked");
        assert!(worker.subtitle.contains(cue), "{}", worker.subtitle);
        assert!(
            view.contains(cue) && !view.contains("Last turn #17:"),
            "{view}"
        );
    }
}

#[test]
fn overview_keeps_scroll_offset_when_moving_up_with_two_line_rows() {
    let mut app = populated();
    let lead: AgentId = "lead-a".into();
    app.agents[1].held = 1;
    app.agents.retain(|row| row.id != AgentId::from("worker"));
    for index in 0..5 {
        let mut worker = row(&format!("worker-{index}"));
        worker.parent_id = Some(lead.clone());
        worker.cwd.clear();
        worker.held = 1;
        app.agents.push(worker);
    }
    app.open_project_desk();
    app.open_project_overview(lead);
    app.desk.select(Some(RowId::Chat("worker-4".into())));
    let at_bottom = paint_overview_page(&mut app, 40, 13);
    assert_eq!(app.desk.scroll, 1, "{at_bottom}");
    let first_before = app
        .desk
        .hits
        .iter()
        .find_map(|hit| match &hit.action {
            Action::Row(id) => Some((id.clone(), hit.area.y)),
            _ => None,
        })
        .unwrap();

    app.desk.select(Some(RowId::Chat("worker-3".into())));
    let one_row_up = paint_overview_page(&mut app, 40, 13);
    let first_after = app
        .desk
        .hits
        .iter()
        .find_map(|hit| match &hit.action {
            Action::Row(id) => Some((id.clone(), hit.area.y)),
            _ => None,
        })
        .unwrap();
    assert_eq!(app.desk.scroll, 1, "{one_row_up}");
    assert_eq!(first_after, first_before, "{one_row_up}");
    assert!(
        one_row_up
            .lines()
            .next()
            .unwrap()
            .contains("lead-a / Overview")
    );
    assert!(
        app.desk
            .hits
            .iter()
            .all(|hit| { hit.area.height > 0 && hit.area.bottom() <= app.desk.pane.bottom() })
    );
}

#[test]
fn removed_overview_selection_cannot_open_a_same_name_replacement() {
    let mut app = populated();
    let lead: AgentId = "lead-a".into();
    let old = RowId::Chat("worker".into());
    app.open_project_desk();
    app.open_project_overview(lead.clone());
    app.desk.select(Some(old.clone()));
    paint(&mut app, 40, 22);
    let at = app
        .desk
        .hits
        .iter()
        .find(|hit| hit.action == Action::Row(old.clone()))
        .unwrap()
        .area;
    app.mouse(MouseEventKind::Down(MouseButton::Left), at.x, at.y);
    app.agents.retain(|row| row.id.0 != "worker");
    let mut replacement = row("replacement");
    replacement.name = "worker".into();
    replacement.parent_id = Some(lead.clone());
    app.agents.push(replacement);
    // Old geometry and highlight still exist until the next frame. Neither
    // release nor Enter can activate a different agent (or a removed one).
    app.mouse(MouseEventKind::Up(MouseButton::Left), at.x, at.y);
    app.key(key(KeyCode::Enter));
    paint(&mut app, 40, 22);
    assert_eq!(app.desk.page(), Some(&Page::Overview(lead.clone())));
    assert_eq!(app.selected, Some("director".into()));
    assert!(!app.desk.selection_visible);
    app.key(key(KeyCode::Down));
    paint(&mut app, 40, 22);
    assert_eq!(app.desk.selected(), Some(&RowId::Chat(lead)));
    app.key(key(KeyCode::Down));
    paint(&mut app, 40, 22);
    app.key(key(KeyCode::Enter));
    assert_eq!(app.selected, Some("replacement".into()));
}
