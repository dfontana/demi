use super::*;
use crate::worker::Completion;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton};
use demi_protocol::agent::{Lifecycle, StopReason};
use ratatui::backend::TestBackend;
use serde_json::json;

fn chat() -> App {
    let agent: AgentRow = serde_json::from_value(json!({
        "id":"agent", "name":"agent", "role":"worker", "depth":0,
        "harness":"pi", "cwd":"/tmp", "lifecycle":{"state":"running"},
        "status":"idle", "openRequests":0
    }))
    .unwrap();
    App {
        selected: Some(agent.id.clone()),
        editor_agent: Some(agent.id.clone()),
        agents: vec![agent],
        focus: Focus::Input,
        link: LinkState {
            connected: true,
            ..LinkState::default()
        },
        ..App::default()
    }
}

fn press(app: &mut App, code: KeyCode) {
    app.key(KeyEvent::new(code, KeyModifiers::NONE));
}

fn screen(app: &mut App) -> String {
    let mut terminal = Terminal::new(TestBackend::new(100, 25)).unwrap();
    terminal.draw(|frame| app.draw(frame)).unwrap();
    terminal
        .backend()
        .buffer()
        .content()
        .chunks(100)
        .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

fn command(app: &mut App, name: &str, action: &str) {
    app.commands.insert(
        "agent".into(),
        vec![
            serde_json::from_value(json!({"name":name,"description":"test command",
            "source":"builtin","action":action}))
            .unwrap(),
        ],
    );
    for ch in format!("/{name}").chars() {
        press(app, KeyCode::Char(ch));
    }
}

fn request_thinking(app: &mut App) -> Completion {
    command(app, "thinking", "thinking");
    press(app, KeyCode::Char(' '));
    let Some(Work::Models {
        id,
        kind,
        revision,
        cycle,
    }) = app.pending.take()
    else {
        panic!("/thinking followed by a space should request choices");
    };
    app.command_lane = super::sync::CommandLane::Owner;
    Completion::Models {
        id,
        kind,
        revision,
        cycle,
        result: Ok(ModelsResult {
            thinking_levels: vec!["off".into(), "high".into()],
            ..ModelsResult::default()
        }),
    }
}

#[test]
fn thinking_picker_swallows_paste_and_escape_returns_the_original_draft() {
    let mut app = chat();
    let completion = request_thinking(&mut app);
    app.complete(completion);
    assert!(screen(&mut app).contains("Choose thinking level"));
    let draft_revision = app.editor_revision;
    app.paste("clipboard text");
    press(&mut app, KeyCode::Esc);
    assert_eq!(app.editor.text(), "/thinking ");
    assert_eq!(app.editor_revision, draft_revision);
    assert!(app.pending.is_none());
    assert!(!screen(&mut app).contains("Choose thinking level"));
}

#[test]
fn a_delete_result_over_help_owns_wheel_and_escape() {
    let mut app = chat();
    app.focus = Focus::Transcript;
    app.agents[0].lifecycle = Lifecycle::Stopped(StopReason::User);
    for ch in " od".chars() {
        press(&mut app, KeyCode::Char(ch));
    }
    press(&mut app, KeyCode::Enter);
    let Some(Work::Remove { id, choice }) = app.pending.take() else {
        panic!("the delete dialog should request removal");
    };
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::Char('?'));
    assert!(app.help);
    app.complete(Completion::Removed {
        id,
        choice,
        result: Err(OperationError::Refused("long explanation ".repeat(200))),
    });
    assert!(screen(&mut app).contains("was not deleted"));
    let result = app.hit_rects.remove_result;
    app.mouse(MouseEventKind::ScrollDown, 0, 0);
    assert_eq!(app.help_scroll, 0);
    assert!(screen(&mut app).contains("was not deleted"));
    app.mouse(MouseEventKind::ScrollDown, result.x + 1, result.y + 1);
    assert!(!screen(&mut app).contains("was not deleted"));
    press(&mut app, KeyCode::Esc);
    assert!(app.help && app.remove.is_none());
    press(&mut app, KeyCode::Esc);
    assert!(!app.help);
}

#[test]
fn inline_native_panel_owns_paste_and_blocks_the_pane_until_closed() {
    let mut app = chat();
    command(&mut app, "panel", "native_panel");
    press(&mut app, KeyCode::Enter);
    assert!(app.panels.active());
    screen(&mut app);
    let transcript = app.hit_rects.transcript_inner;
    app.mouse(MouseEventKind::ScrollDown, transcript.x, transcript.y);
    app.mouse(
        MouseEventKind::Down(MouseButton::Left),
        transcript.x,
        transcript.y,
    );
    assert_eq!(app.focus, Focus::Input);
    assert_eq!(app.transcript.view.scroll, 0);
    app.paste("panel filter");
    assert!(screen(&mut app).contains("Filter: panel filter"));
    let draft = app.editor.text();
    press(&mut app, KeyCode::Esc);
    assert!(app.panels.active());
    app.paste("ignored in browse mode");
    press(&mut app, KeyCode::Esc);
    assert!(!app.panels.active());
    assert_eq!(app.editor.text(), draft);
    app.paste(" composer again");
    assert!(app.editor.text().contains("composer again"));
}

#[test]
fn reserved_native_panel_wins_over_a_same_name_prompt() {
    let mut app = chat();
    app.commands.insert("agent".into(), serde_json::from_value(json!([
        {"name":"panel", "description":"ordinary prompt", "source":"builtin", "action":"prompt"},
        {"name":"panel", "description":"reserved panel", "source":"extension", "action":"native_panel"}
    ])).unwrap());
    app.paste("/panel");
    press(&mut app, KeyCode::Enter);
    assert!(app.panels.active());
    assert!(app.pending.is_none());
    assert_eq!(app.editor.text(), "/panel");
    assert!(app.history.is_empty());
}

#[test]
fn a_background_attach_is_not_an_input_owner_for_a_native_panel() {
    let mut app = chat();
    app.start_action(HostAction::Attach("other".into()));
    app.action.as_mut().unwrap().request.take(); // Attach is waiting, not a mutation slot.
    app.paste("/panel");
    press(&mut app, KeyCode::Enter);
    app.complete(Completion::Commands {
        id: "agent".into(),
        result: Ok(vec![serde_json::from_value(json!({"name":"panel", "description":"test panel", "source":"extension", "action":"native_panel"})).unwrap()]),
    });
    assert!(app.panels.active());
    assert_eq!(
        app.action.as_ref().unwrap().attach_phase(),
        Some(AttachPhase::Waiting)
    );
}

fn click_transcript(app: &mut App) {
    screen(app);
    let transcript = app.hit_rects.transcript_inner;
    for kind in [
        MouseEventKind::Down(MouseButton::Left),
        MouseEventKind::Up(MouseButton::Left),
    ] {
        app.mouse(kind, transcript.x, transcript.y);
    }
    assert_eq!(app.focus, Focus::Transcript);
}

#[test]
fn late_thinking_choices_do_not_displace_quit_confirmation() {
    let mut app = chat();
    let completion = request_thinking(&mut app);
    click_transcript(&mut app);
    press(&mut app, KeyCode::Char('q'));
    assert!(screen(&mut app).contains("Quit Demi TUI?"));
    app.complete(completion);
    let rendered = screen(&mut app);
    assert!(rendered.contains("Quit Demi TUI?"), "{rendered}");
    assert!(!rendered.contains("Choose thinking level"), "{rendered}");
    press(&mut app, KeyCode::Esc);
    assert!(app.quit_confirmation.is_none());
    assert_eq!(app.editor.text(), "/thinking ");
    assert!(app.pending.is_none());
}

#[test]
fn returning_to_input_does_not_revive_an_abandoned_thinking_chooser() {
    let mut app = chat();
    let completion = request_thinking(&mut app);
    click_transcript(&mut app);
    app.reconcile_pending_picker(); // Event loop after leaving the composer.
    press(&mut app, KeyCode::Tab); // Projects
    press(&mut app, KeyCode::Tab); // Composer
    assert_eq!(app.focus, Focus::Input);
    app.complete(completion);
    assert!(!screen(&mut app).contains("Choose thinking level"));
    assert_eq!(app.editor.text(), "/thinking ");
}

#[test]
fn bare_deferred_thinking_cannot_start_another_query_behind_a_confirmation() {
    for cached in [true, false] {
        let mut app = chat();
        let completion = if cached {
            let completion = request_thinking(&mut app);
            press(&mut app, KeyCode::Enter);
            completion
        } else {
            app.paste("/thinking");
            press(&mut app, KeyCode::Enter);
            Completion::Commands {
                id: "agent".into(),
                result: Ok(vec![serde_json::from_value(json!({"name":"thinking", "description":"test", "source":"builtin", "action":"thinking"})).unwrap()]),
            }
        };
        click_transcript(&mut app);
        press(&mut app, KeyCode::Char('q'));
        assert!(screen(&mut app).contains("Quit Demi TUI?"));
        app.complete(completion);
        assert!(screen(&mut app).contains("Quit Demi TUI?"));
        assert!(
            app.pending.is_none(),
            "picker-only read started behind Quit, cached={cached}"
        );
        assert!(app.editor.text().starts_with("/thinking"));
    }
}

#[test]
fn submitted_thinking_argument_can_finish_once_while_viewing_inbox() {
    let mut app = chat();
    let completion = request_thinking(&mut app);
    for ch in "high".chars() {
        press(&mut app, KeyCode::Char(ch));
    }
    press(&mut app, KeyCode::Enter);
    assert!(screen(&mut app).contains("Will run if unchanged"));
    click_transcript(&mut app);
    press(&mut app, KeyCode::Char(' '));
    press(&mut app, KeyCode::Char('i'));
    assert_eq!(app.focus, Focus::Inbox);
    app.complete(completion);
    assert_eq!(app.focus, Focus::Inbox);
    assert!(!screen(&mut app).contains("Choose thinking level"));
    assert!(matches!(app.pending.take(), Some(Work::Configure {
        id, model: None, thinking: Some(level), ..
    }) if id == AgentId::from("agent") && level == "high"));
}
