use super::tests::{key, paint, populated};
use super::*;
use crate::app::{Snapshot, test_support::row};
use crate::worker::Completion;
use demi_protocol::agent::{Diffstat, RunStatus, SettledTurnSummary, StopReason};
use demi_protocol::delivery::TurnStatus;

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
            assert!(rows[1].subtitle.contains("Last turn #3: done"));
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
