use super::*;
use crossterm::event::{MouseButton, MouseEventKind};
use demi_protocol::agent::McpSel;
use demi_protocol::mcp::McpTransport;
use demi_protocol::project::{ProjectMcpCatalog, ProjectMcpEntry};

fn draft() -> App {
    let mut app = app();
    app.set_project_mcp_available(true);
    app.editor.set_text("Unrelated General draft");
    keys(&mut app, " n");
    app
}

pub(super) fn catalog() -> ProjectMcpCatalog {
    ProjectMcpCatalog {
        global_sha256: Some("b".repeat(64)),
        default: McpSel::Inherit,
        servers: vec![
            ProjectMcpEntry {
                name: "files".into(),
                source: "/fixture/shared project/.mcp.json".into(),
                repository_id: Some("fixture".into()),
                sha256: "a".repeat(64),
                transport: McpTransport::Stdio,
            },
            ProjectMcpEntry {
                name: "wiki".into(),
                repository_id: None,
                source: "/fixture/global/mcp.json".into(),
                sha256: "b".repeat(64),
                transport: McpTransport::Http,
            },
            ProjectMcpEntry {
                name: "broken".into(),
                repository_id: None,
                source: "/fixture/global/mcp.json".into(),
                sha256: "b".repeat(64),
                transport: McpTransport::Invalid,
            },
        ],
    }
}

fn read(app: &mut App, repository: Option<&str>) -> DeskRead {
    let Some(Work::DeskRead(request @ DeskRead::ProjectMcpCatalog { .. })) = app.panel_work()
    else {
        panic!("draft sheet must read the static catalog, not a live panel")
    };
    let DeskRead::ProjectMcpCatalog { params, .. } = &request else {
        unreachable!()
    };
    assert_eq!(params.director_id.0, "director");
    assert_eq!(params.repository.as_deref(), repository);
    request
}

pub(super) fn finish(app: &mut App, repository: Option<&str>, catalog: ProjectMcpCatalog) {
    let request = read(app, repository);
    app.desk_read_done(request, Ok(DeskReadResult::ProjectMcpCatalog(catalog)));
    assert!(
        app.panel_work().is_none(),
        "no live polling or other operations"
    );
    assert!(app.pending.is_none());
}

#[test]
fn existing_sheet_controls_pin_only_explicit_rows_and_keep_the_prompt() {
    for (width, height) in [(40, 22), (54, 28), (120, 24)] {
        let mut app = draft();
        app.set_project_repository_argument("/fixture/shared project");
        app.paste("Plan the fixture, not General");
        esc(&mut app);
        keys(&mut app, " cp");
        finish(&mut app, Some("/fixture/shared project"), catalog());
        let view = paint(&mut app, width, height);
        for expected in [
            "/mcp · Draft · ↑/↓ choose · / filter",
            "files · Off",
            "wiki · Off",
            "broken · Invalid",
            "Space: Enable (repo)",
            "Esc panel close",
            "mcp 0/2",
        ] {
            assert!(
                view.contains(expected),
                "missing {expected:?} at {width}x{height}:\n{view}"
            );
        }
        assert_eq!(view.contains("r refresh"), width >= 54, "{view}");
        for clutter in [
            "Enter send",
            "· draft",
            ".mcp.json",
            "stdio",
            "D:",
            "N:",
            "Restart",
            "Re-authenticate",
        ] {
            assert!(!view.contains(clutter), "{clutter}: {view}");
        }
        keys(&mut app, "RA ");
        let enabled = paint(&mut app, width, height);
        assert!(
            enabled.contains("files · Enabled") && enabled.contains("Space: Disable · D: Defaults"),
            "{enabled}"
        );
        keys(&mut app, "jj"); // invalid definition cannot be enabled
        paint(&mut app, width, height);
        keys(&mut app, " ");
        keys(&mut app, "k");
        paint(&mut app, width, height);
        keys(&mut app, " ");
        esc(&mut app);
        assert!(
            app.panel_work().is_none(),
            "closing the draft never closes a remote panel"
        );
        assert!(app.pending.is_none());
        assert_eq!(app.editor.text(), "Unrelated General draft");
        assert!(paint(&mut app, width, height).contains("mcp 2/2"));
        let (params, key) = create(&mut app, "");
        assert_eq!(params.text, "Plan the fixture, not General");
        assert_eq!(params.mcp.as_ref().unwrap().servers, catalog().servers[..2]);
        assert!(app.project_create_dispatchable(&params));
        assert!(!app.project_create_dispatchable(&ProjectCreateParams {
            mcp: None,
            ..params.clone()
        }));
        app.set_project_mcp_available(false);
        assert!(!app.project_create_dispatchable(&params));
        app.project_create_done(
            key,
            Err(OperationError::Unconfirmed("No correlated receipt".into())),
        );
        let held = paint(&mut app, width, height);
        assert!(held.contains("Start not confirmed") && held.contains("mcp 2/2"));
        assert!(held.contains("Plan the fixture, not General"));
        keys(&mut app, " cp");
        assert!(!app.project_mcp_panel_active());
        assert!(app.panel_work().is_none());
    }
}

#[test]
fn toggling_pins_other_named_globals_but_never_substitutes_a_repository_winner() {
    let mut app = draft();
    app.set_project_repository_argument("/fixture/shared project");
    app.open_project_mcp(false);
    let mut named = catalog();
    named.default = McpSel::Names(vec!["wiki".into()]);
    finish(&mut app, Some("/fixture/shared project"), named.clone());
    let view = paint(&mut app, 40, 22);
    assert!(
        view.contains("wiki · Enabled") && view.contains("mcp 1/2"),
        "{view}"
    );
    keys(&mut app, " ");
    assert!(paint(&mut app, 40, 22).contains("mcp 2/2"));
    esc(&mut app);
    let (params, _) = create(&mut app, "Keep the named global.");
    assert_eq!(params.mcp.unwrap().servers, named.servers[..2]);

    for hidden in ["files", "missing"] {
        let mut app = draft();
        app.set_project_repository_argument("/fixture/shared project");
        app.open_project_mcp(false);
        let mut inventory = named.clone();
        inventory.default = McpSel::Names(vec![hidden.into()]);
        finish(&mut app, Some("/fixture/shared project"), inventory);
        let view = paint(&mut app, 40, 22);
        assert!(
            view.contains("mcp default") && view.contains("N: Disable all"),
            "{view}"
        );
        assert!(
            !view.contains("mcp 0/2") && !view.contains("Space: Enable"),
            "{view}"
        );
        keys(&mut app, " ");
        assert!(paint(&mut app, 40, 22).contains("mcp default"));
        keys(&mut app, "N");
        let view = paint(&mut app, 40, 22);
        assert!(
            view.contains("Space: Enable (repo)") && view.contains("mcp 0/2"),
            "{view}"
        );
        keys(&mut app, " ");
        esc(&mut app);
        let (params, _) = create(&mut app, "Choose the repository winner.");
        assert_eq!(params.mcp.unwrap().servers, [named.servers[0].clone()]);
    }
}

#[test]
fn slash_and_footer_use_one_local_sheet_with_explicit_empty_and_reset() {
    let mut app = draft();
    app.paste("/mcp");
    paint(&mut app, 40, 22);
    enter(&mut app);
    let mut empty = catalog();
    empty.servers.clear();
    finish(&mut app, None, empty.clone());
    let view = paint(&mut app, 40, 22);
    assert!(
        view.contains("No configured servers") && view.contains("N: Disable all"),
        "{view}"
    );
    keys(&mut app, "N");
    esc(&mut app);
    assert_eq!(app.project_draft_editor().unwrap().0.text(), "");
    assert!(paint(&mut app, 40, 22).contains("mcp 0/0"));
    let hit = app
        .desk
        .hits
        .iter()
        .find(|hit| matches!(hit.action, Action::ProjectMcp(..)))
        .unwrap()
        .area;
    app.mouse(MouseEventKind::Down(MouseButton::Left), hit.x, hit.y);
    app.mouse(MouseEventKind::Up(MouseButton::Left), hit.x, hit.y);
    finish(&mut app, None, empty);
    assert!(paint(&mut app, 40, 22).contains("D: Defaults"));
    keys(&mut app, "D");
    esc(&mut app);
    let (params, _) = create(&mut app, "Use unchanged defaults.");
    assert!(params.mcp.is_none());

    let mut app = draft();
    esc(&mut app);
    keys(&mut app, " cp");
    let mut empty = catalog();
    empty.servers.clear();
    finish(&mut app, None, empty);
    paint(&mut app, 40, 22);
    keys(&mut app, "N");
    esc(&mut app);
    let (params, _) = create(&mut app, "No MCP for this run.");
    let selection = params.mcp.expect("explicit empty is not absent");
    assert!(selection.servers.is_empty());
    assert_eq!(selection.global_sha256, catalog().global_sha256);
}

#[test]
fn identical_truncated_invalid_rows_never_trap_navigation() {
    let mut app = draft();
    let mut inventory = catalog();
    let mut invalid = inventory.servers.pop().unwrap();
    invalid.name = format!("{}…", "a".repeat(96));
    inventory.servers.splice(..0, [invalid.clone(), invalid]);
    app.open_project_mcp(false);
    finish(&mut app, None, inventory);
    paint(&mut app, 40, 22);
    keys(&mut app, "jj");
    let view = paint(&mut app, 40, 22);
    assert!(view.contains("Space: Enable (repo)"), "{view}");
}

#[test]
fn long_focused_names_are_reviewable_before_enabling_either_definition() {
    for (width, height) in [(40, 22), (54, 28), (120, 24)] {
        let mut app = draft();
        app.set_project_repository_argument("/fixture/shared project");
        app.paste(&"A long draft should leave the MCP identity legible.\n".repeat(12));
        let mut inventory = catalog();
        let shared = "same-prefix-".repeat(8);
        let first = format!("{}-Alpha", &shared[..90]);
        let second = format!("{}-Bravo", &shared[..90]);
        inventory.servers[0].name = first.clone();
        inventory.servers[1].name = second.clone();
        app.open_project_mcp(false);
        finish(&mut app, Some("/fixture/shared project"), inventory);
        let view = paint(&mut app, width, height);
        if width < 96 {
            for line in first.as_bytes().chunks(width as usize) {
                let line = std::str::from_utf8(line).unwrap();
                assert!(
                    view.lines().any(|row| row.trim_end() == line),
                    "missing exact fragment {line:?}:\n{view}"
                );
            }
            assert!(
                !view.contains("-Bravo"),
                "only the focused name needs extra rows: {view}"
            );
        } else {
            assert!(view.contains(&first));
        }
        assert!(view.contains("Space: Enable"), "{view}");
        keys(&mut app, "j");
        let view = paint(&mut app, width, height);
        assert!(
            view.contains("-Bravo") && view.contains("Space: Enable"),
            "{view}"
        );
        keys(&mut app, " ");
        esc(&mut app);
        let (params, _) = create(&mut app, "");
        assert_eq!(params.mcp.unwrap().servers[0].name, second);
    }
}

#[test]
fn stale_explicit_empty_can_stay_off_without_enabling_named_defaults() {
    let mut app = draft();
    let mut named = catalog();
    named.default = McpSel::Names(vec!["wiki".into()]);
    app.open_project_mcp(false);
    finish(&mut app, None, named.clone());
    keys(&mut app, "j");
    assert!(paint(&mut app, 40, 22).contains("Space: Disable"));
    keys(&mut app, " r");
    named.global_sha256 = Some("e".repeat(64));
    named.servers[1].sha256 = "e".repeat(64);
    finish(&mut app, None, named.clone());
    let view = paint(&mut app, 40, 22);
    assert!(
        view.contains("MCP changed · N to keep off") && view.contains("N: Keep off"),
        "{view}"
    );
    assert!(!view.contains("D: Defaults") && !view.contains("wiki · Enabled"));
    keys(&mut app, "DN");
    let view = paint(&mut app, 40, 22);
    assert!(
        view.contains("mcp 0/2") && view.contains("D: Defaults"),
        "{view}"
    );
    esc(&mut app);
    let (params, _) = create(&mut app, "Keep MCP off.");
    let selection = params.mcp.unwrap();
    assert!(selection.servers.is_empty());
    assert_eq!(selection.global_sha256, named.global_sha256);
}

#[test]
fn known_stale_refusal_blocks_start_until_explicit_review() {
    for reason in [
        "MCP choices changed or are invalid; reopen /mcp to review them",
        "Check repo .mcp.json: malformed file",
        "Check global mcp.json: malformed file",
    ] {
        let mut app = draft();
        app.open_project_mcp(false);
        finish(&mut app, None, catalog());
        paint(&mut app, 40, 22);
        keys(&mut app, " ");
        esc(&mut app);
        let (_, key) = create(&mut app, "Retain the refusable opening.");
        app.project_create_done(key, Err(OperationError::Refused(reason.into())));
        let view = paint(&mut app, 40, 22);
        assert!(
            view.contains("mcp review") && view.contains("Retain the refusable opening."),
            "{view}"
        );
        assert!(!view.contains("Enter send"), "{view}");
        enter(&mut app);
        assert!(app.pending.is_none());
        app.open_project_mcp(false);
        finish(&mut app, None, catalog());
        let view = paint(&mut app, 40, 22);
        assert!(
            view.contains("Esc panel close") && view.contains("mcp review"),
            "{view}"
        );
        keys(&mut app, "D");
        esc(&mut app);
        let (params, _) = create(&mut app, "");
        assert!(params.mcp.is_none());
    }
}

#[test]
fn failed_catalog_names_the_source_without_exposing_error_details_and_marks_review() {
    for (error, summary) in [
        (
            "Check repo .mcp.json: internal details",
            "Check repo .mcp.json · r retry",
        ),
        (
            "Check global mcp.json: internal details",
            "Check global mcp.json · r retry",
        ),
        (
            "Check repo .mcp.json: MCP catalog exceeds 100 servers; internal details",
            "MCP catalog exceeds 100 servers",
        ),
    ] {
        let mut app = draft();
        app.open_project_mcp(false);
        finish(&mut app, None, catalog());
        paint(&mut app, 40, 22);
        keys(&mut app, " ");
        keys(&mut app, "r");
        let request = read(&mut app, None);
        app.desk_read_done(request, Err(error.into()));
        let view = paint(&mut app, 40, 22);
        assert!(
            view.contains(summary) && view.contains("mcp review"),
            "{view}"
        );
        assert!(
            view.contains("D: Defaults") && !view.contains("internal details"),
            "{view}"
        );
        assert!(
            !view.contains("N: Disable all"),
            "no inventory to pin: {view}"
        );
    }
}

#[test]
fn footer_counts_all_valid_definitions_not_filtered_rows_or_general() {
    let mut app = draft();
    app.open_project_mcp(false);
    let mut inventory = catalog();
    inventory.servers.push(ProjectMcpEntry {
        name: "tasks".into(),
        ..inventory.servers[1].clone()
    });
    finish(&mut app, None, inventory);
    keys(&mut app, "/wiki");
    enter(&mut app);
    let filtered = paint(&mut app, 40, 22);
    assert!(
        filtered.contains("wiki") && !filtered.contains("files ·"),
        "{filtered}"
    );
    keys(&mut app, " ");
    assert!(paint(&mut app, 40, 22).contains("mcp 1/3"));
    keys(&mut app, " ");
    esc(&mut app);
    assert!(paint(&mut app, 40, 22).contains("mcp 0/3"));
    app.dismiss_project_desk();
    assert!(!paint(&mut app, 40, 22).contains("mcp 0/3"));
}

#[test]
fn stale_catalog_after_cancel_refresh_and_source_switch_cannot_rebind() {
    let mut app = draft();
    app.set_project_repository_argument("/before");
    esc(&mut app);
    keys(&mut app, " cp");
    let canceled = read(&mut app, Some("/before"));
    esc(&mut app);
    keys(&mut app, " cp");
    let stale = read(&mut app, Some("/before"));
    keys(&mut app, "r");
    let current = read(&mut app, Some("/before"));
    for bad in [canceled, stale] {
        app.desk_read_done(bad, Ok(DeskReadResult::ProjectMcpCatalog(catalog())));
        let view = paint(&mut app, 40, 22);
        assert!(view.contains("Reading MCP definitions"), "{view}");
        assert!(!view.contains("Space: Enable"), "{view}");
    }
    app.desk_read_done(current, Ok(DeskReadResult::ProjectMcpCatalog(catalog())));
    paint(&mut app, 40, 22);
    keys(&mut app, " ");
    esc(&mut app);
    app.set_project_repository_argument("/before/./");
    let equivalent = paint(&mut app, 40, 22);
    assert!(
        equivalent.contains("mcp 1/2") && !equivalent.contains("MCP changed"),
        "{equivalent}"
    );
    app.set_project_repository_argument("/after");
    app.paste("The source changed.");
    let page = paint(&mut app, 40, 22);
    assert!(page.contains("MCP changed · review with /mcp"), "{page}");
    assert!(!page.contains("Enter send"));
    enter(&mut app);
    assert!(app.pending.is_none());
    app.open_project_mcp(false);
    let mut shifted = catalog();
    shifted.servers[0].source = "/after/.mcp.json".into();
    finish(&mut app, Some("/after"), shifted.clone());
    let view = paint(&mut app, 40, 22);
    assert!(
        view.matches("MCP changed").count() == 1
            && view.contains("MCP changed · D to reset")
            && view.contains("D: Defaults")
            && !view.contains("Space: Enable"),
        "{view}"
    );
    keys(&mut app, " "); // no implicit replacement by name
    esc(&mut app);
    assert!(paint(&mut app, 40, 22).contains("mcp review"));
    app.open_project_mcp(false);
    finish(&mut app, Some("/after"), shifted.clone());
    paint(&mut app, 40, 22);
    keys(&mut app, "D");
    assert!(paint(&mut app, 40, 22).contains("Space: Enable"));
    keys(&mut app, " ");
    esc(&mut app);
    let (params, _) = create(&mut app, "");
    assert_eq!(params.mcp.unwrap().servers, [shifted.servers[0].clone()]);
}
