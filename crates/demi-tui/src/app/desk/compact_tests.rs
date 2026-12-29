use super::tests::{key, paint, populated};
use super::*;
use crate::app::AgentDraft;
use crate::app::test_support::row;
use crate::editor::Editor;
use ratatui::style::Color;
use ratatui::{Terminal, backend::TestBackend};

fn hit(app: &App, id: RowId) -> Rect {
    app.desk
        .hits
        .iter()
        .find(|hit| hit.action == Action::Row(id.clone()))
        .expect("row painted")
        .area
}

fn child(id: &str, parent: &str) -> AgentRow {
    let mut agent = row(id);
    agent.parent_id = Some(parent.into());
    // Deliberately contradict the actual edge and share workspace evidence.
    agent.depth = 29;
    agent.workspace_id = Some("same-workspace".into());
    agent
}

#[test]
fn compact_desk_guides_follow_actual_parent_edges() {
    for (width, height) in [(40, 22), (54, 28), (120, 24)] {
        let mut app = populated();
        let mut peer = row("peer-root");
        peer.role = Role::Director;
        app.agents.extend([
            child("worker2", "lead-a"),
            child("deeper", "deep"),
            child("deep", "worker"),
            child("deep2", "worker"),
            peer,
            child("peer-project", "peer-root"),
            child("orphan", "absent"),
        ]);
        for row in &mut app.agents[1..4] {
            row.workspace_id = Some("same-workspace".into());
        }
        app.paste("Keep this draft on General");
        app.open_project_desk();
        app.desk.select(Some(RowId::Lead("lead-a".into())));
        let folded = paint(&mut app, width, height);
        assert_eq!(folded.matches("Project desk").count(), 1, "{folded}");
        assert!(
            !folded.contains("To director")
                && !folded.contains("ctx ")
                && !folded.contains("Handler "),
            "{folded}"
        );
        assert!(
            folded.contains("▸ lead-a") && !folded.contains("deeper"),
            "{folded}"
        );
        app.key(key(KeyCode::Right));
        let view = paint(&mut app, width, height);
        let children = [
            ("worker", "├ worker "),
            ("deep", "│ ├ deep "),
            ("deeper", "│ │ └ deeper "),
            ("deep2", "│ └ deep2 "),
            ("worker2", "└ worker2 "),
        ];
        let lead_y = hit(&app, RowId::Lead("lead-a".into())).y;
        let view_lines = view.lines().collect::<Vec<_>>();
        let name_column = |y: u16, name: &str| {
            let line = view_lines[usize::from(y)];
            line[..line.find(name).expect("name painted")].width()
        };
        let lead_x = name_column(lead_y, "lead-a");
        assert!(name_column(lead_y + 1, "worker") > lead_x, "{view}");
        assert!(
            name_column(lead_y + 2, "deep") > name_column(lead_y + 1, "worker"),
            "{view}"
        );
        assert!(
            name_column(lead_y + 3, "deeper") > name_column(lead_y + 2, "deep"),
            "{view}"
        );
        for (index, (id, want)) in children.into_iter().enumerate() {
            let area = hit(&app, RowId::Chat(id.into()));
            assert_eq!(area.height, 1, "{view}");
            assert_eq!(area.y, lead_y + 1 + index as u16, "{view}");
            assert!(
                view.lines().nth(area.y.into()).unwrap().contains(want),
                "{view}"
            );
        }
        let sibling = hit(&app, RowId::Lead("lead-b".into()));
        assert_eq!((sibling.y, sibling.height), (lead_y + 6, 1), "{view}");
        assert!(
            view_lines[usize::from(sibling.y)].starts_with("    lead-b"),
            "{view}"
        );
        assert_eq!(name_column(sibling.y, "lead-b"), lead_x, "{view}");
        assert!(
            !view.contains("peer-project") && view.contains("orphan"),
            "{view}"
        );
        assert_eq!(app.editor_agent, Some("director".into()));
        assert_eq!(app.editor.text(), "Keep this draft on General");
        app.key(key(KeyCode::Left));
        assert!(!paint(&mut app, width, 23).contains("deeper"));
    }
}

#[test]
fn childless_standard_and_planning_projects_keep_a_blank_disclosure_slot() {
    for (width, height) in [(40, 22), (54, 28), (120, 24)] {
        for name_revision in [None, Some(1)] {
            let mut app = populated();
            let id = AgentId::from("lead-b");
            app.agents
                .iter_mut()
                .find(|row| row.id == id)
                .unwrap()
                .lightweight_name_revision = name_revision;
            app.open_project_desk();
            app.desk.select(Some(RowId::Lead(id.clone())));
            let view = paint(&mut app, width, height);
            let row = hit(&app, RowId::Lead(id.clone())).y;
            assert!(
                view.lines()
                    .nth(usize::from(row))
                    .unwrap()
                    .starts_with("›   lead-b"),
                "{view}"
            );
            app.key(key(KeyCode::Right));
            assert_eq!(paint(&mut app, width, height), view);
            app.key(key(KeyCode::Enter));
            assert_eq!(app.desk.page(), Some(&Page::Overview(id)));
        }
    }
}

#[test]
fn desk_distinguishes_idle_settled_active_and_unverified_work_on_phones() {
    use demi_protocol::agent::{Diffstat, RunStatus, SettledTurnSummary};
    use demi_protocol::delivery::TurnStatus;

    let done = SettledTurnSummary {
        turn: 7,
        status: TurnStatus::Done,
        report_outcome: None,
    };
    for (width, height) in [(40, 22), (54, 28)] {
        let mut app = populated();
        let lead = RowId::Lead("lead-a".into());
        let never = RowId::Lead("lead-b".into());
        let lead_row = &mut app.agents[1];
        lead_row.lifecycle = Lifecycle::Parked { auto: None };
        lead_row.last_settled_turn = Some(done);
        lead_row.workspace_id = Some("real-managed-workspace".into());
        lead_row.workspace_creator = Some(lead_row.id.clone());
        lead_row.workspace_base = Some("base".into());
        lead_row.jj_workspace = Some("desk-fixture".into());
        lead_row.diffstat = Some(Diffstat {
            files: 4,
            added: 10,
            removed: 3,
        });
        app.agents.push(child("deep", "worker"));
        app.open_project_desk();
        app.desk.select(Some(lead.clone()));
        let row_at = |view: &str, y: u16| view.lines().nth(y.into()).unwrap().to_owned();
        let view = paint(&mut app, width, height);
        assert!(
            row_at(&view, hit(&app, never.clone()).y).ends_with("Idle"),
            "{view}"
        );
        assert!(
            row_at(&view, hit(&app, lead.clone()).y).ends_with("Last turn done"),
            "{view}"
        );
        assert!(
            view.contains("lead-a · parked · Last turn #7: done")
                && view.contains("Last sampled: 4 changed files")
                && view.contains("integration not checked"),
            "{view}"
        );

        // A shared workspace borrower has the same diff but is not its producer.
        app.agents[1].workspace_creator = Some("worker".into());
        assert!(!paint(&mut app, width, height).contains("4 changed files"));
        app.agents[2].lifecycle = Lifecycle::Parked { auto: None };
        let view = paint(&mut app, width, height);
        assert!(
            row_at(&view, hit(&app, never).y).ends_with("parked"),
            "{view}"
        );

        // An active grandchild remains visible on the collapsed project row.
        app.agents[4].status = RunStatus::Tool;
        let view = paint(&mut app, width, height);
        assert!(
            row_at(&view, hit(&app, lead.clone()).y).ends_with("Worker active"),
            "{view}"
        );
        assert!(
            !view.contains("Last turn done")
                && view.contains("lead-a · Worker active")
                && view.contains("#7: done")
                && !view.contains("deep"),
            "{view}"
        );
        app.agents[4].status = RunStatus::Idle;
        app.agents[4].open_requests = 1;
        let view = paint(&mut app, width, height);
        assert!(
            row_at(&view, hit(&app, lead.clone()).y).ends_with("Inbox"),
            "{view}"
        );
        assert!(
            view.contains("Open request · check Inbox") && !view.contains("Last turn done"),
            "{view}"
        );
        app.agents[4].open_requests = 0;
        app.agents[4].held = 1;
        let view = paint(&mut app, width, height);
        assert!(
            row_at(&view, hit(&app, lead.clone()).y).ends_with("Worker pending"),
            "{view}"
        );
        app.agents[4].held = 0;
        app.agents[1].last_settled_turn = Some(SettledTurnSummary {
            turn: 8,
            status: TurnStatus::Error,
            report_outcome: None,
        });
        let view = paint(&mut app, width, height);
        assert!(
            row_at(&view, hit(&app, lead.clone()).y).ends_with("Last turn failed")
                && view.contains("Last turn #8: failed"),
            "{view}"
        );

        app.agents[1].last_settled_turn = Some(done);
        app.agents[1].workspace_stale = true;
        let view = paint(&mut app, width, height);
        assert!(
            row_at(&view, hit(&app, lead.clone()).y).ends_with("Workspace stale")
                && !view.contains("Last turn done"),
            "{view}"
        );
        app.link.lists_due = true;
        let view = paint(&mut app, width, height);
        assert!(
            row_at(&view, hit(&app, lead).y).ends_with("Status unknown")
                && !view.contains("Last turn #7")
                && !view.contains("integration not checked"),
            "{view}"
        );
        assert!(app.pending.is_none());
    }
}

#[test]
fn desk_report_issues_survive_an_older_report_but_do_not_mask_current_work() {
    use demi_protocol::agent::{ReportOutcome, RunStatus, SettledTurnSummary};
    use demi_protocol::delivery::TurnStatus;
    use demi_protocol::ids::Timestamp;
    use demi_protocol::project::{ProjectScope, ProjectUpdate};

    for (outcome, label) in [
        (ReportOutcome::Missing, "Report missing"),
        (ReportOutcome::Blocked, "Report blocked"),
    ] {
        let mut app = populated();
        let lead = AgentId::from("lead-a");
        let root = AgentId::from("director");
        app.desk_updates_loaded(
            root.clone(),
            Ok(vec![ProjectUpdate {
                scope: ProjectScope {
                    director_id: root,
                    lead_id: lead.clone(),
                },
                latest: "older".into(),
                turn: 5,
                settled_at: Timestamp(5),
                checkpoint: None,
            }]),
        );
        app.agents[1].last_settled_turn = Some(SettledTurnSummary {
            turn: 6,
            status: TurnStatus::Done,
            report_outcome: Some(outcome),
        });
        app.open_project_desk();
        app.desk.select(Some(RowId::Lead(lead.clone())));
        for (width, height) in [(40, 22), (54, 28)] {
            let screen = paint(&mut app, width, height);
            let at = hit(&app, RowId::Lead(lead.clone()));
            assert!(
                screen.lines().nth(at.y.into()).unwrap().ends_with(label),
                "{screen}"
            );
            assert_eq!(
                app.desk_update_count(),
                Some(1),
                "previous report remains pending"
            );
        }
        app.open_project_overview(lead.clone());
        let screen = paint(&mut app, 40, 22);
        assert!(screen.contains(label), "{screen}");
        app.desk_back();
        app.agents[1].status = RunStatus::Tool;
        let screen = paint(&mut app, 54, 28);
        assert!(!screen.contains(label), "{screen}");
        assert_eq!(app.desk_update_count(), Some(1));
    }
}

#[test]
fn only_the_selected_direct_lead_explains_an_absent_report_witness() {
    use demi_protocol::agent::SettledTurnSummary;
    use demi_protocol::delivery::TurnStatus;

    let mut app = populated();
    let lead = AgentId::from("lead-a");
    let proof = ProjectAuthority {
        lead_id: lead.clone(),
        director_id: "director".into(),
        revision: 1,
        handler: ProjectHandler::Owner,
    };
    for index in [1, 3] {
        app.agents[index].project_authority = Some(proof.clone());
        app.agents[index].last_settled_turn = Some(SettledTurnSummary {
            turn: 7,
            status: TurnStatus::Done,
            report_outcome: None,
        });
    }
    app.open_project_desk();
    app.desk.expanded.insert(lead.clone());
    for selected in [
        RowId::General("director".into()),
        RowId::Chat("worker".into()),
    ] {
        app.desk.select(Some(selected));
        let view = paint(&mut app, 54, 28);
        assert!(!view.contains("no verified report"), "{view}");
    }
    app.desk.select(Some(RowId::Lead(lead.clone())));
    for (width, height) in [(40, 22), (54, 28)] {
        let view = paint(&mut app, width, height);
        let at = hit(&app, RowId::Lead(lead.clone()));
        assert!(
            view.lines()
                .nth(at.y.into())
                .unwrap()
                .ends_with("Last turn done"),
            "{view}"
        );
        assert!(
            view.contains("Turn #7: done · no verified report"),
            "{view}"
        );
        assert!(
            !view.contains("Report missing") && !view.contains("Report blocked"),
            "{view}"
        );
    }
    app.agents[1].last_settled_turn.as_mut().unwrap().status = TurnStatus::Error;
    let view = paint(&mut app, 54, 28);
    assert!(
        view.contains("Last turn failed") && !view.contains("no verified report"),
        "{view}"
    );
}

#[test]
fn compact_desk_handler_attention_and_draft_are_independent_and_scoped() {
    let mut app = populated();
    app.agents[0].name = "Ada".into();
    app.direct.supported = true;
    app.direct.fresh = true;
    for (index, handler) in [(1, ProjectHandler::Owner), (2, ProjectHandler::Director)] {
        let member = &mut app.agents[index];
        member.project_authority = Some(ProjectAuthority {
            lead_id: member.id.clone(),
            director_id: "director".into(),
            handler,
            revision: 0,
        });
    }
    app.agents.push(child("unverified", "director"));
    app.agents[1].held = 2;
    app.agents[3].open_requests = 1;
    app.drafts.insert(
        "lead-a".into(),
        AgentDraft {
            editor: Editor::new("private draft"),
            revision: 0,
        },
    );
    app.note_project_gap(&"lead-a".into());
    app.open_project_desk();
    app.desk.select(Some(RowId::Lead("lead-a".into())));
    app.key(key(KeyCode::Right));
    let mut terminal = Terminal::new(TestBackend::new(40, 23)).unwrap();
    terminal.draw(|frame| app.draw(frame)).unwrap();
    let buf = terminal.backend().buffer();
    let inspect = |id: RowId, needle: &str| {
        let area = hit(&app, id);
        let line = (area.x..area.right())
            .map(|x| buf[(x, area.y)].symbol())
            .collect::<String>();
        assert!(line.contains(needle), "{line}");
        (line, area)
    };
    for (id, needle, color) in [
        ("lead-a", "You", Color::Cyan),
        ("lead-b", "Ada", Color::Green),
        ("unverified", "?", Color::Reset),
    ] {
        let (line, area) = inspect(RowId::Lead(id.into()), needle);
        let col = line[..line.find(needle).unwrap()].width() as u16;
        assert_eq!(buf[(area.x + col, area.y)].fg, color, "{line}");
        assert!(!line.contains("handling"), "{line}");
        assert_eq!(line.contains("✎ ⏸"), id == "lead-a", "{line}");
        assert_eq!(line.contains("Inbox !"), id == "lead-a", "{line}");
    }
    let (worker, _) = inspect(RowId::Chat("worker".into()), "Inbox");
    assert!(
        !worker.contains("You") && !worker.contains('✎') && !worker.contains('⏸'),
        "{worker}"
    );
    let view = paint(&mut app, 40, 23);
    assert!(
        view.contains("lead-a · You ✎ ⏸") && !view.contains("You/name/?"),
        "{view}"
    );
    assert!(
        view.contains("You handling · Lead draft held · 2 held"),
        "{view}"
    );
    assert!(!view.contains("private draft"), "{view}");
}

#[test]
fn overview_keeps_context_and_navigable_rows_without_action_chrome() {
    for (width, height) in [(40, 22), (54, 28), (40, 40), (80, 24), (120, 24)] {
        let mut app = populated();
        app.agents[0].name = "Demi".into();
        app.agents[1].name = "Atlas".into();
        app.agents[1].jj_workspace = Some("demi-atlas".into());
        app.direct.supported = true;
        app.direct.fresh = true;
        let lead: AgentId = "lead-a".into();
        let authority = ProjectAuthority {
            lead_id: lead.clone(),
            director_id: "director".into(),
            revision: 0,
            handler: ProjectHandler::Director,
        };
        app.agents[1].project_authority = Some(authority.clone());
        app.open_project_desk();
        app.open_project_overview(lead.clone());
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| app.draw(frame)).unwrap();
        let buffer = terminal.backend().buffer();
        let text = |rect: Rect| {
            (rect.x..rect.right())
                .map(|x| buffer[(x, rect.y)].symbol())
                .collect::<String>()
        };
        let pane = app.desk.pane;
        assert!(text(pane).starts_with("Atlas / Overview"));
        assert_eq!(buffer[(pane.x, pane.y)].fg, theme::ACCENT_COLOR);
        assert!(
            text(Rect {
                y: pane.y + 1,
                ..pane
            })
            .starts_with("Project · Demi handling")
        );
        assert!(
            app.desk
                .hits
                .iter()
                .all(|hit| { matches!(hit.action, Action::Row(_) | Action::Back) })
        );
        let chat = app
            .desk
            .hits
            .iter()
            .find(|hit| hit.action == Action::Row(RowId::Chat(lead.clone())))
            .unwrap();
        assert!(text(chat.area).contains("Atlas · ws:demi-atlas@"));
        assert!(!text(chat.area).contains("lead chat"));
        let worker = app
            .desk
            .hits
            .iter()
            .find(|hit| hit.action == Action::Row(RowId::Chat("worker".into())))
            .unwrap();
        assert_eq!(worker.area.y, chat.area.y + 1, "empty context has no row");
        let overview = (pane.y..pane.bottom())
            .map(|y| text(Rect { y, ..pane }))
            .collect::<Vec<_>>()
            .join("\n");
        for hint in [
            "Enter view chat",
            "Space p h",
            "l lead",
            "New discussion",
            "Check handler",
        ] {
            assert!(!overview.contains(hint), "{overview}");
        }
        assert_eq!(
            app.selected,
            Some("director".into()),
            "the Deck never rewrites chat focus"
        );
    }
}

#[test]
fn compact_desk_disclosure_tracks_scroll_and_ignores_stale_releases() {
    use MouseEventKind::{Down, Up};
    let left = MouseButton::Left;
    let mut app = populated();
    let lead = AgentId::from("lead-a");
    for i in 0..20 {
        app.agents.push(child(&format!("filler-{i}"), "director"));
    }
    app.agents.push(child("deep", "worker"));
    app.open_project_desk();
    let unscrolled = paint(&mut app, 40, 16);
    assert!(!unscrolled.contains("lead-a"), "{unscrolled}");
    app.desk.select(Some(RowId::Lead(lead.clone())));
    let triangle = |view: &str, marker: char| {
        let pattern = format!("{marker} lead-a");
        view.lines()
            .enumerate()
            .find_map(|(y, line)| {
                line.find(&pattern)
                    .map(|offset| Position::new(line[..offset].width() as u16, y as u16))
            })
            .expect("lead disclosure painted")
    };
    let view = paint(&mut app, 40, 16);
    let at = triangle(&view, '▸');
    assert!(app.desk.scroll > 0);

    app.desk_mouse(Down(left), at);
    app.desk_mouse(MouseEventKind::ScrollRight, at);
    app.desk_mouse(Up(left), at);
    assert!(!app.desk.expanded.contains(&lead));

    app.desk_mouse(Down(left), at);
    app.open_director_picker();
    paint(&mut app, 40, 16);
    app.cancel_chat_picker();
    paint(&mut app, 40, 16);
    app.desk_mouse(Up(left), at);
    assert!(!app.desk.expanded.contains(&lead));

    // Even if the new paint uses the same position, a pre-resize press is stale.
    app.desk_mouse(Down(left), at);
    app.terminal_resized();
    assert_eq!(triangle(&paint(&mut app, 40, 16), '▸'), at);
    app.desk_mouse(Up(left), at);
    assert!(!app.desk.expanded.contains(&lead));

    // Release over the space immediately after the glyph: not a disclosure click
    // and not permission to open the underlying row.
    app.desk_mouse(Down(left), at);
    app.desk_mouse(Up(left), Position::new(at.x + 1, at.y));
    assert_eq!(app.desk.page(), Some(&Page::Projects));
    assert!(!app.desk.expanded.contains(&lead));

    // The last child can disappear after the press, before a repaint.
    app.desk_mouse(Down(left), at);
    app.agents.retain(|row| row.id != "worker".into());
    app.desk_mouse(Up(left), at);
    assert_eq!(app.desk.page(), Some(&Page::Projects));
    assert!(!app.desk.expanded.contains(&lead));
    app.agents.push(child("worker", "lead-a"));
    let at = triangle(&paint(&mut app, 40, 16), '▸');
    app.desk_mouse(Down(left), at);
    app.desk_mouse(Up(left), at);
    assert!(app.desk.expanded.contains(&lead));

    // Collapsing a branch that contains the highlight leaves it on the lead.
    app.desk.select(Some(RowId::Chat("deep".into())));
    let at = triangle(&paint(&mut app, 40, 16), '▾');
    app.desk_mouse(Down(left), at);
    app.desk_mouse(Up(left), at);
    let view = paint(&mut app, 40, 16);
    assert!(
        view.contains("› ▸ lead-a") && !view.contains("deep"),
        "{view}"
    );
    assert_eq!(app.selected, Some("director".into()));
}

#[test]
fn expanding_a_long_branch_above_the_highlight_keeps_the_triangle_in_view() {
    let mut app = populated();
    for n in 0..20 {
        app.agents.push(child(&format!("child-{n}"), "lead-a"));
    }
    app.open_project_desk();
    app.desk.select(Some(RowId::Lead("lead-b".into())));
    paint(&mut app, 40, 16);
    let at = hit(&app, RowId::Lead("lead-a".into()));
    let glyph = Position::new(at.x + 2, at.y);
    app.desk_mouse(MouseEventKind::Down(MouseButton::Left), glyph);
    app.desk_mouse(MouseEventKind::Up(MouseButton::Left), glyph);
    let view = paint(&mut app, 40, 16);
    assert!(
        view.contains("▾ lead-a") && view.contains("child-0"),
        "{view}"
    );
    assert_eq!(app.selected, Some("director".into()));
}

#[test]
fn compact_desk_does_not_bind_a_disclosure_when_the_glyph_is_not_painted() {
    let mut app = populated();
    let lead = AgentId::from("lead-a");
    app.open_project_desk();
    app.desk.select(Some(RowId::Lead(lead)));
    for width in [3, 4] {
        let view = paint(&mut app, width, 16);
        let hits: Vec<_> = app
            .desk
            .hits
            .iter()
            .filter(|hit| matches!(hit.action, Action::Disclosure { .. }))
            .collect();
        if width == 3 {
            assert!(!view.contains('▸') && hits.is_empty(), "{view}");
        } else {
            assert!(view.contains('▸'), "{view}");
            let [hit] = hits.as_slice() else {
                panic!("expected one disclosure hit")
            };
            assert_eq!((hit.area.x, hit.area.width, hit.area.height), (2, 1, 1));
        }
    }
    app.open_project_command_target();
    let view = paint(&mut app, 40, 16);
    assert!(view.contains("lead-a") && !view.contains('▸'), "{view}");
    assert!(
        !app.desk
            .hits
            .iter()
            .any(|hit| matches!(hit.action, Action::Disclosure { .. }))
    );
}

#[test]
fn compact_desk_scroll_and_click_keep_exact_descendant_target() {
    let mut app = populated();
    for i in 2..=21 {
        app.agents.push(child(&format!("worker{i}"), "lead-a"));
    }
    app.agents.push(child("deep", "worker20"));
    app.paste("General draft stays put");
    app.open_project_desk();
    app.desk.select(Some(RowId::Lead("lead-a".into())));
    app.key(key(KeyCode::Right));
    let view = paint(&mut app, 40, 16);
    assert!(!view.contains("worker20"), "{view}");
    let at = Position::new(app.desk.pane.x, app.desk.pane.y);
    for _ in 0..20 {
        app.desk_mouse(MouseEventKind::ScrollDown, at);
    }
    let view = paint(&mut app, 40, 16);
    assert_eq!(
        app.desk.selected(),
        Some(&RowId::Chat("worker20".into())),
        "{view}"
    );
    assert!(app.desk.scroll > 0);
    assert_eq!(app.selected, Some("director".into()));
    app.key(key(KeyCode::Down));
    paint(&mut app, 40, 16);
    let area = hit(&app, RowId::Chat("deep".into()));
    assert_eq!(area.height, 1);
    let at = Position::new(area.right() - 1, area.y);
    app.desk_mouse(MouseEventKind::Down(MouseButton::Left), at);
    app.desk_mouse(MouseEventKind::Up(MouseButton::Left), at);
    assert_eq!(app.selected, Some("deep".into()));
    assert_eq!(app.editor_agent, Some("deep".into()));
    assert_eq!(
        app.drafts.get(&"director".into()).unwrap().editor.text(),
        "General draft stays put"
    );
    assert!(app.pending.is_none() && !app.desk_is_open());
}
