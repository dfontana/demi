//! Responsive chrome witnesses built from normalized protocol rows only.

use super::host::{DeskRead, DeskReadResult};
use super::test_support::row;
use super::*;
use crate::worker::Completion;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton};
use demi_protocol::agent::{Lifecycle, RunStatus};
use demi_protocol::authority::{ProjectAuthority, ProjectHandler};
use demi_protocol::ids::Timestamp;
use demi_protocol::project::{ProjectScope, ProjectUpdate, ProjectUpdatesParams};
use demi_render::model::{Item, ItemBody};
use ratatui::backend::TestBackend;
use ratatui::style::{Color, Modifier};
use serde_json::json;
use unicode_width::UnicodeWidthStr;

fn fixture() -> App {
    let mut director = row("root");
    director.role = Role::Director;
    director.name = "Demi".into();
    director.model = Some("openai/gpt-6.3-astra".into());
    director.thinking = Some("high".into());
    director.status = RunStatus::Thinking;
    director.usage = serde_json::from_value(json!({
        "input":84102,"output":5234,"cacheRead":17834,"cacheWrite":872,
        "costUsd":3.4217,"at":32760000,"context":{"window":200000,"used":42000,"percent":21.0}
    }))
    .unwrap();
    director
        .extension_status
        .insert("mcp".into(), "MCP 2 on".into());
    let mut west = row("west");
    west.name = "atlas-csv-compatibility-west-migration-review".into();
    west.parent_id = Some(director.id.clone());
    west.depth = 1;
    west.status = RunStatus::WaitingInput;
    west.model = Some("openai/gpt-6.2-sol".into());
    west.thinking = Some("xhigh".into());
    west.workspace_stale = true;
    west.jj_workspace = Some("demi-atlas-west".into());
    west.workspace_id = Some("workspace-west".into());
    west.cwd = "/examples/repositories/atlas/workspaces/long-west-name".into();
    let mut east = west.clone();
    east.id = "east".into();
    east.name = "atlas-csv-compatibility-east-migration-review".into();
    east.status = RunStatus::Tool;
    let mut leaf = row("vale");
    leaf.name = "Vale".into();
    leaf.parent_id = Some(west.id.clone());
    leaf.depth = 2;
    leaf.status = RunStatus::Tool;
    let mut app = App {
        agents: vec![director, west, east, leaf],
        selected: Some("root".into()),
        editor_agent: Some("root".into()),
        focus: Focus::Input,
        link: LinkState {
            connected: true,
            state: Link::Up,
            ..LinkState::default()
        },
        reduce_motion: false,
        ..App::default()
    };
    app.inbox.requests.push(serde_json::from_value(json!({
        "id":"rq-1", "agentId":"west", "createdAt":1, "nativeId":"r1",
        "body":{"kind":"elicitation","request":{"mode":"form","sessionId":"s","message":"Keep both versions?","requestedSchema":{"type":"object","properties":{}}}}
    })).unwrap());
    app.editor.set_text("Which readers still use total?");
    app.transcript.agent = app.selected.clone();
    app.transcript.hydration = Hydration::Ready(None);
    app.transcript.view = TranscriptView::new(vec![
        Item {
            id: 0,
            rev: 0,
            body: ItemBody::User("Can we show the preview at noon?".into()),
        },
        Item {
            id: 1,
            rev: 0,
            body: ItemBody::Assistant("I'll check with the migration leads.".into()),
        },
    ]);
    app
}

fn paint(app: &mut App, width: u16, height: u16) -> ratatui::buffer::Buffer {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|f| app.draw(f)).unwrap();
    terminal.backend().buffer().clone()
}

fn screen(app: &mut App, width: u16, height: u16) -> String {
    let buffer = paint(app, width, height);
    (0..height)
        .map(|y| {
            let row: String = (0..width).map(|x| buffer[(x, y)].symbol()).collect();
            format!("{}\n", row.trim_end())
        })
        .collect()
}

const SIZES: [(u16, u16); 5] = [(40, 22), (40, 40), (54, 28), (80, 24), (120, 24)];

fn press(app: &mut App, code: KeyCode) {
    app.key(KeyEvent::new(code, KeyModifiers::NONE));
}

fn phone_fixture(handler: ProjectHandler) -> (App, ProjectScope) {
    phone_fixture_with_update_count(handler, 1)
}

fn phone_fixture_with_update_count(
    handler: ProjectHandler,
    update_count: usize,
) -> (App, ProjectScope) {
    let mut app = fixture();
    app.agents[0].name = "director".into();
    app.agents[0].status = RunStatus::Idle;
    app.agents[1].name = "Atlas".into();
    app.agents[1].usage = app.agents[0].usage.clone();
    app.agents[1].workspace_stale = false;
    let scope = ProjectScope {
        director_id: "root".into(),
        lead_id: "west".into(),
    };
    for index in [1, 2, 3] {
        app.agents[index].project_authority = Some(ProjectAuthority {
            lead_id: if index == 2 {
                "east".into()
            } else {
                scope.lead_id.clone()
            },
            director_id: scope.director_id.clone(),
            handler,
            revision: 7,
        });
    }
    app.direct_snapshot(true);
    app.direct.quiet_take_supported = true;
    app.direct.quiet_supported = true;
    app.command_lane = sync::CommandLane::Owner;
    app.complete(Completion::DeskRead(
        DeskRead::Updates(ProjectUpdatesParams {
            director_id: scope.director_id.clone(),
        }),
        Ok(DeskReadResult::Updates(
            (0..update_count)
                .map(|index| ProjectUpdate {
                    scope: scope.clone(),
                    latest: format!("reply-{}", index + 1).as_str().into(),
                    turn: index as u32 + 1,
                    settled_at: Timestamp(10),
                    checkpoint: None,
                })
                .collect(),
        )),
    ));
    app.focus = Focus::Transcript;
    (app, scope)
}

fn select_lead(app: &mut App, scope: &ProjectScope) {
    app.selected = Some(scope.lead_id.clone());
    app.sync_editor_agent();
    app.transcript.agent = app.selected.clone();
}

fn click_text(app: &mut App, text: &str, label: &str) {
    // Click the last cell as well as validating the text is complete: the
    // logical hit should extend beyond the first character of the badge.
    let (y, x) = text
        .lines()
        .enumerate()
        .find_map(|(y, line)| {
            let offset = line.find(label)?;
            Some((y, line[..offset].width() + label.width() - 1))
        })
        .unwrap_or_else(|| panic!("No hit for {label}:\n{text}"));
    app.mouse(MouseEventKind::Down(MouseButton::Left), x as u16, y as u16);
}

#[test]
fn updates_pill_keeps_its_colors_and_click_target_inline_compact_and_on_the_rule() {
    for (width, height, y, label, no_inbox) in [
        (120, 24, 0, "Updates 1", false),
        (54, 28, 0, "Updates 1", true),
        (44, 16, 0, "Upd 1", false),
        (40, 22, 3, "Updates 1", false),
    ] {
        let prepare = || {
            let (mut app, _) = phone_fixture(ProjectHandler::Director);
            if no_inbox {
                app.agents[0].name = "Demi".into();
                app.inbox.requests.clear();
            }
            app
        };
        let mut app = prepare();
        let buffer = paint(&mut app, width, height);
        let line: String = (0..width).map(|x| buffer[(x, y)].symbol()).collect();
        let pill_start = width - label.len() as u16 - 2;
        assert!(
            line.ends_with(&format!(" {label} ")),
            "{width}×{height}: {line}"
        );
        for x in pill_start..width {
            let cell = &buffer[(x, y)];
            // Reverse video displays the foreground as the fill and the background as ink.
            assert_eq!(cell.fg, Color::Rgb(144, 122, 169));
            assert_eq!(cell.bg, Color::Rgb(250, 244, 237));
            assert_eq!(cell.modifier, Modifier::BOLD | Modifier::REVERSED);
        }
        let gap = &buffer[(pill_start - 1, y)];
        assert_eq!(gap.symbol(), " ");
        assert_eq!((gap.fg, gap.bg), (Color::Reset, Color::Reset));
        assert!(gap.modifier.is_empty());
        app.mouse(MouseEventKind::Down(MouseButton::Left), pill_start - 1, y);
        assert!(!app.desk_on_updates());
        if width == 54 {
            let controls = " Demi ▾   General ▾ ";
            let right = "  Updates 1 ";
            let filler = usize::from(width) - controls.width() - right.width();
            assert_eq!(line, format!("{controls}{}{right}", " ".repeat(filler)));
            assert!(!line.contains("Inbox"), "{line}");
        }
        for x in [pill_start, width - 1] {
            let mut clickable = prepare();
            paint(&mut clickable, width, height);
            clickable.mouse(MouseEventKind::Down(MouseButton::Left), x, y);
            assert!(
                clickable.desk_on_updates(),
                "{width}×{height} x={x}: {line}"
            );
        }
    }
}

#[test]
fn narrow_header_keeps_inbox_and_multi_digit_update_count_visible() {
    let (mut app, _) = phone_fixture_with_update_count(ProjectHandler::Director, 12);
    let request = app.inbox.requests[0].clone();
    app.inbox.requests.resize(12, request);
    let narrow = screen(&mut app, 40, 22);
    assert!(narrow.contains("Inbox 12"), "{narrow}");
    assert!(narrow.contains("Updates 12"), "{narrow}");

    // No rule row and only eight cells left: keep the tappable count.
    let tight = screen(&mut app, 44, 16);
    assert!(tight.contains("Inbox 12"), "{tight}");
    click_text(&mut app, &tight, "Upd 12");
    assert!(app.desk_on_updates());
}

#[test]
fn phone_header_keeps_mode_exact_address_metrics_and_distinct_count_hits() {
    for (width, height) in SIZES {
        let (mut app, _) = phone_fixture(ProjectHandler::Director);
        let quiet = screen(&mut app, width, height);
        for label in [
            "Quiet",
            "General",
            "To director  openai/gpt-6.3-astra:high",
            "42k/200k · 21%",
            "$3.4217",
            "Inbox 1",
            "Updates 1",
        ] {
            assert!(
                quiet.contains(label),
                "{width}×{height} missing {label}:\n{quiet}"
            );
        }
        press(&mut app, KeyCode::Char(' '));
        let commands = screen(&mut app, width, height);
        assert!(commands.contains("Show All"), "{commands}");
        press(&mut app, KeyCode::Char('v'));
        let Some(Work::SetChatPresentation(view)) = app.chat_work() else {
            panic!("Space v did not request a view change");
        };
        app.chat_presentation_done(view, Ok(()));
        let all = screen(&mut app, width, height);
        assert!(all.contains("All") && !all.contains("Quiet"), "{all}");
        assert_eq!(
            all.matches("To director  openai/gpt-6.3-astra:high")
                .count(),
            1
        );
        click_text(&mut app, &all, "Inbox 1");
        assert_eq!(app.focus, Focus::Inbox);

        let (mut app, _) = phone_fixture(ProjectHandler::Director);
        app.inbox.requests.clear();
        let no_inbox = screen(&mut app, width, height);
        assert!(!no_inbox.contains("Inbox"), "{no_inbox}");
        click_text(&mut app, &no_inbox, "Updates 1");
        assert!(app.desk_is_open());
        assert!(screen(&mut app, width, height).contains("Turn 1"));
    }
}

#[test]
fn chat_menu_has_no_route_to_the_retired_activity_view() {
    let mut app = fixture();
    app.focus = Focus::Transcript;
    press(&mut app, KeyCode::Char(' '));
    press(&mut app, KeyCode::Char('c'));
    let menu = screen(&mut app, 54, 28);
    assert!(menu.contains("Identity & usage"), "{menu}");
    assert!(!menu.contains("Who’s active"), "{menu}");

    press(&mut app, KeyCode::Char('a'));
    assert_eq!(
        app.leader.as_ref().map(|leader| leader.menu),
        Some(super::help::LeaderMenu::Chat)
    );
    assert!(app.chat_header.detail.is_none());
    let after = screen(&mut app, 54, 28);
    assert!(after.contains("No command for c a"), "{after}");
    assert!(!after.contains("Who’s active"), "{after}");

    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::Char('i'));
    assert_eq!(app.focus, Focus::Input, "i still enters the composer");
}

#[test]
fn phone_waiting_request_hint_matches_the_transcript_route() {
    for handler in [ProjectHandler::Owner, ProjectHandler::Director] {
        for (width, height) in SIZES {
            let (mut app, scope) = phone_fixture(handler);
            select_lead(&mut app, &scope);
            let waiting = screen(&mut app, width, height);
            let label = match handler {
                ProjectHandler::Owner => "You handling",
                ProjectHandler::Director => "Director handling",
            };
            for expectation in [
                label,
                "Inbox 1",
                "Updates 1",
                "Quiet",
                "To Atlas  openai/gpt-6.2-sol:xhigh",
            ] {
                assert!(
                    waiting.contains(expectation),
                    "{width}×{height} missing {expectation}:\n{waiting}"
                );
            }
            let footer = waiting.lines().last().unwrap();
            assert!(
                footer.contains(if width <= 54 {
                    "Enter request"
                } else {
                    "Enter open request"
                }),
                "{footer}"
            );
            if handler == ProjectHandler::Director {
                assert!(!footer.contains("i compose"), "{footer}");
                assert!(footer.contains("Send unavailable"), "{footer}");
                if width >= 54 {
                    assert!(footer.contains("Space p h Take over"), "{footer}");
                }
            }
            let request = app.inbox.requests[0].id.clone();
            press(&mut app, KeyCode::Enter);
            assert_eq!(app.focus, Focus::Inbox);
            assert_eq!(app.inbox.request, Some(request));
            assert!(app.pending.is_none(), "opening does not answer the request");

            let (mut app, scope) = phone_fixture(handler);
            select_lead(&mut app, &scope);
            let header = screen(&mut app, width, height);
            click_text(&mut app, &header, label);
            assert!(app.input_owner() == InputOwner::Direct);
        }
    }

    let (mut app, scope) = phone_fixture(ProjectHandler::Director);
    select_lead(&mut app, &scope);
    app.transcript.view.set_chat_blocks([(1, false)].into());
    screen(&mut app, 54, 28);
    press(&mut app, KeyCode::Char('.'));
    assert_eq!(app.transcript.view.focused, Some(1));
    let focused = screen(&mut app, 54, 28);
    assert!(!focused.lines().last().unwrap().contains("Enter request"));
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.focus, Focus::Transcript);
    app.focus = Focus::Input;
    let input = screen(&mut app, 54, 28);
    assert!(!input.lines().last().unwrap().contains("Enter request"));
}

#[test]
fn project_menu_leaves_the_retired_suffix_unbound_without_losing_the_chat_draft() {
    for (width, height) in [(40, 22), (120, 24)] {
        let (mut app, scope) = phone_fixture(ProjectHandler::Owner);
        app.set_lightweight_projects_available(true);
        app.agents[1].lightweight_name_revision = Some(7);
        select_lead(&mut app, &scope);
        app.editor.set_text("Unsent Atlas draft");
        let revision = app.editor_revision;
        app.open_project_desk();
        screen(&mut app, width, height);
        press(&mut app, KeyCode::Enter);
        assert!(app.project_overview());

        press(&mut app, KeyCode::Char(' '));
        press(&mut app, KeyCode::Char('p'));
        let menu = screen(&mut app, width, height);
        assert!(menu.contains("r  Rename project"), "{menu}");
        press(&mut app, KeyCode::Char('n'));
        let unavailable = screen(&mut app, width, height);
        assert!(unavailable.contains("No command for p n"), "{unavailable}");
        assert!(app.project_overview());
        assert!(app.pending.is_none() && app.send_wait.is_none());
        assert_eq!(app.editor.text(), "Unsent Atlas draft");
        assert_eq!(app.editor_revision, revision);
    }
}

#[test]
fn handler_for_a_retained_command_scope_never_labels_a_different_chat() {
    let (mut app, scope) = phone_fixture(ProjectHandler::Director);
    select_lead(&mut app, &scope);
    app.agents[2].name = "Mirror".into();
    app.agents[2].project_authority.as_mut().unwrap().handler = ProjectHandler::Owner;
    app.open_project_command_target();
    let chooser = screen(&mut app, 40, 22);
    let (y, x) = chooser
        .lines()
        .enumerate()
        .find_map(|(y, line)| Some((y, line.find("Mirror")?)))
        .unwrap();
    for kind in [
        MouseEventKind::Down(MouseButton::Left),
        MouseEventKind::Up(MouseButton::Left),
    ] {
        app.mouse(kind, x as u16, y as u16);
    }
    screen(&mut app, 40, 22);
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.desk_project_target(), Some("east".into()));
    app.clear_leader(); // Keep the retained scope, without the command overlay.
    let screen = screen(&mut app, 40, 22);
    assert!(
        screen.contains("Atlas ▾") && screen.contains("To Atlas"),
        "{screen}"
    );
    assert!(
        !screen.contains("You handling") && !screen.contains("Director handling"),
        "{screen}"
    );
    assert!(!screen.contains("Space p h"), "{screen}");
}

#[test]
fn pending_labels_share_echo_only_with_confirmed_work() {
    let mut app = fixture();
    app.agents.truncate(1);
    let id: AgentId = "root".into();
    app.agents[0].status = RunStatus::Idle;
    assert!(app.queue(Work::Send(Submission::new(
        id.clone(),
        "hold text".into(),
        SendMode::Auto,
        0
    ))));
    let echo_and_label = |app: &mut App, label: &str, moving: bool| {
        let buffer = paint(app, 54, 28);
        let y = app.hit_rects.input_rect.y;
        let rule: String = (0..54).map(|x| buffer[(x, y)].symbol()).collect();
        let ink: Vec<_> = (0..54)
            .map(|x| &buffer[(x, y)])
            .filter(|cell| matches!(cell.symbol(), "·" | "•" | "●"))
            .collect();
        assert!(rule.contains(label), "{rule}");
        if moving {
            assert_eq!(
                ink.iter().map(|c| c.symbol()).collect::<String>(),
                "··●●●··"
            );
            assert!(
                ink.iter()
                    .all(|c| c.fg == Color::Reset && c.modifier == Modifier::BOLD)
            );
        } else {
            assert!(ink.is_empty(), "{rule}");
        }
    };
    echo_and_label(&mut app, "Sending to Demi…", false);
    app.agents[0].status = RunStatus::Tool;
    echo_and_label(&mut app, "Sending to Demi…", true);
    app.reduce_motion = true;
    echo_and_label(&mut app, "Sending to Demi…", false);
    app.reduce_motion = false;
    app.link.snapshot_inflight = true;
    echo_and_label(&mut app, "Sending to Demi…", false);
    app.link.snapshot_inflight = false;
    app.pending = None;
    let _ = app.queue(Work::Interrupt {
        id: id.clone(),
        conversation_generation: 0,
    });
    let interrupting = screen(&mut app, 54, 28);
    assert!(
        interrupting.contains("Interrupting Demi…"),
        "{interrupting}"
    );
    assert_eq!(app.composer_chrome.echo_cells, 7);
    app.recovery(
        message::RecoveryOrigin::Send(id),
        message::Severity::Warning,
        "Send not confirmed",
        "Socket closed",
    );
    assert!(screen(&mut app, 54, 28).contains("Send not confirmed"));
    assert_eq!(app.composer_chrome.echo_cells, 0);
}

#[test]
fn composer_echo_crops_in_place_without_touching_labels_stash_or_rest_of_rule() {
    let mut app = fixture();
    let agent = app.agents[0].clone();
    let feedback = PaneFeedback {
        input: Some(Line::raw("Go")),
        ..PaneFeedback::default()
    };
    let paint_rule = |app: &mut App, width| {
        let area = Rect::new(0, 0, width, 2);
        let mut terminal = Terminal::new(TestBackend::new(width, 2)).unwrap();
        terminal
            .draw(|frame| {
                app.draw_composer_rule(frame, area, &agent, &feedback, None, theme::ACCENT);
            })
            .unwrap();
        terminal.backend().buffer().clone()
    };
    for (width, echo, stashed) in [
        (7, "", false),
        (8, "●●●", false),
        (9, "·●●●·", false),
        (10, "·●●●·", false),
        (11, "··●●●··", false),
        (12, "··●●●··", false),
        (54, "··●●●··", true),
        (120, "··●●●··", true),
    ] {
        if stashed && !app.has_current_stash() {
            app.stash_current_prompt();
            assert!(app.has_current_stash());
        }
        let cells = echo.chars().count() as u16;
        app.reduce_motion = false;
        let animated = paint_rule(&mut app, width);
        assert_eq!(app.composer_chrome.echo_cells, usize::from(cells));
        app.reduce_motion = true;
        let still = paint_rule(&mut app, width);
        assert_eq!(app.composer_chrome.echo_cells, 0);
        assert_eq!(
            (0..4)
                .map(|x| animated[(x, 0)].symbol())
                .collect::<String>(),
            " Go "
        );
        assert_eq!(
            (4..4 + cells)
                .map(|x| animated[(x, 0)].symbol())
                .collect::<String>(),
            echo
        );
        for x in 0..width {
            if (4..4 + cells).contains(&x) {
                assert_eq!(animated[(x, 0)].fg, Color::Green);
                assert_eq!(animated[(x, 0)].modifier, Modifier::empty());
                assert_eq!(still[(x, 0)].symbol(), "─");
            } else {
                assert_eq!(animated[(x, 0)], still[(x, 0)], "width {width}, column {x}");
            }
        }
        if stashed {
            assert!(
                (0..width)
                    .map(|x| animated[(x, 0)].symbol())
                    .collect::<String>()
                    .ends_with(" ● Stashed ")
            );
        }
    }
}

#[test]
fn composer_rule_avoids_repeating_the_current_chat_and_preserves_other_work() {
    let mut app = fixture();
    let working = screen(&mut app, 54, 28);
    let rule = working
        .lines()
        .nth(usize::from(app.hit_rects.input_rect.y))
        .unwrap();
    assert!(rule.contains("2 workers"), "{rule}");
    assert!(
        !rule.contains("Demi") && !rule.contains("thinking") && !rule.contains("atlas"),
        "{rule}"
    );
    assert!(app.composer_chrome.echo_cells > 0, "{rule}");

    app.agents[0].status = RunStatus::Idle;
    let idle = screen(&mut app, 54, 28);
    let rule = idle
        .lines()
        .nth(usize::from(app.hit_rects.input_rect.y))
        .unwrap();
    assert!(rule.contains("tool") && rule.contains("+1"), "{rule}");
    assert!(
        !rule.contains("Demi") && !rule.contains("idle") && !rule.contains("2 workers"),
        "{rule}"
    );
    assert!(app.composer_chrome.echo_cells > 0, "{rule}");

    let recipient = app.selected.clone();
    let draft = app.editor.text().to_owned();
    app.focus = Focus::Transcript;
    screen(&mut app, 54, 28);
    let input = app.hit_rects.input_rect;
    app.mouse(
        MouseEventKind::Down(MouseButton::Left),
        input.x.saturating_add(1),
        input.y,
    );
    assert!(
        app.chat_header.detail.is_none(),
        "composer click opens no tree view"
    );
    assert_eq!(app.selected, recipient);
    assert_eq!(app.editor.text(), draft);
}

#[test]
fn narrow_header_keeps_rate_limit_and_workspace_staleness_visible() {
    let mut app = fixture();
    let usage = app.agents[0].usage.clone();
    let worker = app
        .agents
        .iter_mut()
        .find(|agent| agent.id.0 == "west")
        .unwrap();
    worker.usage = usage;
    worker.lifecycle =
        Lifecycle::Stopped(demi_protocol::agent::StopReason::RateLimited { resets_at: None });
    app.selected = Some("west".into());
    app.sync_editor_agent();
    app.transcript.agent = app.selected.clone();

    for (width, height) in [(40, 22), (54, 28)] {
        let rendered = screen(&mut app, width, height);
        let header = rendered.lines().take(6).collect::<Vec<_>>().join("\n");
        assert!(
            header.contains("rate limited"),
            "rate limit state missing at {width}x{height}: {header}"
        );
        assert!(
            header.contains("workspace stale") || header.contains("ws stale"),
            "workspace warning missing at {width}x{height}: {header}"
        );
        assert!(header.contains("42k/200k · 21%"), "{header}");
        assert!(header.contains("$3.4217"), "{header}");
    }
}

#[test]
fn responsive_shell_snapshot() {
    let mut app = fixture();
    let mut frames = String::new();
    let mut snapshot = |label: &str, app: &mut App, width, height| {
        frames.push_str(&format!(
            "==== {label} {width}x{height} ====\n{}",
            screen(app, width, height)
        ));
    };
    snapshot("director working", &mut app, 54, 28);
    assert_eq!(app.hit_rects.transcript_inner.height, 21);
    app.open_identity_usage();
    assert!(app.input_owner() == InputOwner::ChatPicker);
    snapshot("usage details", &mut app, 54, 28);
    app.route_chat_picker_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    app.selected = Some("west".into());
    app.sync_editor_agent();
    app.transcript.agent = app.selected.clone();
    app.transcript.hydration = Hydration::Ready(None);
    app.transcript.view = TranscriptView::new(vec![Item {
        id: 0,
        rev: 0,
        body: ItemBody::Assistant("The west fixture still reads total.".into()),
    }]);
    app.editor
        .set_text("Keep the legacy total field in the examples.\nKeep the next version separate.");
    snapshot("worker draft", &mut app, 40, 22);
    snapshot("worker tall", &mut app, 40, 40);
    snapshot("worker desktop", &mut app, 120, 24);
    app.lost("Disconnected: test; reconnecting…".into());
    app.recovery(
        message::RecoveryOrigin::Send("west".into()),
        message::Severity::Warning,
        "Send not confirmed",
        "Socket closed",
    );
    snapshot("offline, send uncertain", &mut app, 80, 24);
    let expected = include_str!("snapshots/project-shell.txt");
    assert!(
        expected == frames,
        "OFFLINE SHELL SNAPSHOTS\n{frames}END SHELL SNAPSHOTS"
    );
}

#[test]
fn details_are_view_only_pinned_to_recipient_and_resize_invalidates_clicks() {
    let mut app = fixture();
    let draft = app.editor.text();
    let chat = screen(&mut app, 54, 28);
    assert!(chat.contains("To Demi") && chat.contains("$3.4217"));
    app.mouse(MouseEventKind::Down(MouseButton::Left), 3, 1);
    assert!(app.chat_header.detail.is_some());
    app.paste("not part of draft");
    let usage = screen(&mut app, 40, 22);
    for expected in [
        "Identity & session usage",
        "200,000",
        "$3.4217",
        "84,102",
        "17,834",
    ] {
        assert!(usage.contains(expected), "missing {expected}\n{usage}");
    }
    app.terminal_resized();
    app.mouse(MouseEventKind::Down(MouseButton::Left), 53, 27);
    assert!(
        app.chat_header.detail.is_some(),
        "invalidated overlay can't take a stale click"
    );
    app.selected = Some("west".into());
    let changed = screen(&mut app, 40, 22);
    assert!(changed.contains("Recipient changed") && !changed.contains("$3.4217"));
    app.route_chat_picker_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert_eq!(app.focus, Focus::Transcript);
    assert_eq!(app.editor.text(), draft);
}

#[test]
fn exact_project_workspace_is_not_a_recipient_change() {
    let mut app = fixture();
    let draft = app.editor.text();
    app.open_workspace_identity(&"vale".into());
    assert!(
        app.chat_header.detail.is_none(),
        "a non-lead is not a Desk workspace target"
    );
    app.open_workspace_identity(&"west".into());
    let workspace = screen(&mut app, 54, 28);
    assert!(
        workspace.contains("Workspace · view only") && workspace.contains("ws:demi-atlas-west@"),
        "{workspace}"
    );
    assert_eq!(
        workspace.matches("$3.4217").count(),
        1,
        "director cost only appears in chrome"
    );
    assert_eq!(app.selected, Some("root".into()));
    app.route_chat_picker_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert_eq!(app.focus, Focus::Input);
    assert_eq!(app.editor.text(), draft);
}
