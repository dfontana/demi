use super::*;
use ratatui::backend::TestBackend;
use std::sync::mpsc::{self, Receiver, Sender};

fn key(c: char) -> KeyEvent {
    KeyEvent::new(CrosstermKeyCode::Char(c), KeyModifiers::NONE)
}
fn code(c: CrosstermKeyCode) -> KeyEvent {
    KeyEvent::new(c, KeyModifiers::NONE)
}
fn ctrl(c: char) -> KeyEvent {
    KeyEvent::new(CrosstermKeyCode::Char(c), KeyModifiers::CONTROL)
}
fn row(id: &str) -> AgentRow {
    serde_json::from_value(json!({"id":id,"name":id,"role":"worker","depth":0,
        "harness":"pi","cwd":"/tmp","lifecycle":{"state":"running"},"status":"idle",
        "openRequests":0,"subagentsRunning":0}))
    .unwrap()
}
fn request(id: &str, agent: &str, property: Value) -> InteractionRequest {
    serde_json::from_value(json!({"id":id,"agentId":agent,"createdAt":1,"nativeId":id,
        "body":{"kind":"elicitation","request":{"mode":"form","sessionId":"s",
        "message":format!("question-{id}"),"requestedSchema":{"type":"object","properties":{"answer":property}}}}})).unwrap()
}
fn text_request(id: &str, agent: &str) -> InteractionRequest {
    request(
        id,
        agent,
        json!({"type":"string","default":format!("default-{id}")}),
    )
}
fn app() -> App {
    App {
        agents: vec![row("agent-a"), row("agent-b")],
        selected: Some("agent-a".into()),
        connected: true,
        ..App::default()
    }
}
fn screen(app: &mut App, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|f| app.draw(f)).unwrap();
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
fn inbox_refresh_preserves_identity_across_reordering_and_resets_on_removal() {
    let mut app = app();
    let a = text_request("A", "agent-a");
    let b = text_request("B", "agent-b");
    app.requests = vec![a.clone(), b.clone()];
    app.open_inbox();
    app.paste("draft for A");
    let draft = app.inbox_editor.text();
    app.requests = vec![b.clone(), a];
    app.clamp_inbox();
    assert_eq!(app.inbox_index, 1);
    assert_eq!(app.inbox_editor.text(), draft);
    app.requests = vec![b];
    app.clamp_inbox();
    assert_eq!(app.inbox_request, Some("B".into()));
    assert_eq!(app.inbox_editor.text(), "default-B");
    app.answer_inbox(false);
    let Some(Work::Respond { id, response, .. }) = app.pending else {
        panic!("no answer")
    };
    assert_eq!(id, RequestId::from("B"));
    assert_eq!(
        serde_json::to_value(response).unwrap()["response"]["content"]["answer"],
        "default-B"
    );
}

#[test]
fn inbox_interrupt_targets_request_agent_and_cancel_is_unambiguous() {
    let mut app = app();
    app.requests = vec![text_request("B", "agent-b")];
    app.open_inbox();
    app.key(ctrl('c'));
    assert!(
        matches!(app.pending.take(), Some(Work::Interrupt(id)) if id == AgentId::from("agent-b"))
    );
    app.mutation_pending = false;
    for ch in "[]x".chars() {
        app.key(key(ch));
    }
    assert_eq!(app.inbox_editor.text(), "default-B[]x");
    assert_eq!(app.inbox_request, Some("B".into()));
    assert!(app.pending.is_none());
    app.key(ctrl('x'));
    let Some(Work::Respond { id, response, .. }) = app.pending else {
        panic!("no cancel")
    };
    assert_eq!(id, RequestId::from("B"));
    assert_eq!(
        serde_json::to_value(response).unwrap()["response"]["action"],
        "cancel"
    );
}

#[test]
fn x_cancels_choices_but_remains_literal_in_text() {
    let mut app = app();
    app.requests = vec![request("A", "agent-a", json!({"type":"boolean"}))];
    app.open_inbox();
    app.key(key('x'));
    assert!(matches!(app.pending, Some(Work::Respond { .. })));
    assert!(app.mutation_pending);
}

#[test]
fn inbox_editor_pending_replace_consumes_question_mark_before_global_help() {
    let mut app = app();
    app.requests = vec![text_request("A", "agent-a")];
    app.open_inbox();

    for key_event in [
        code(CrosstermKeyCode::Esc),
        key('g'),
        key('h'),
        key('r'),
        key('?'),
        key('Z'),
    ] {
        app.key(key_event);
    }

    assert!(!app.help);
    assert_eq!(app.focus, Focus::Inbox);
    assert_eq!(app.inbox_editor.text(), "?efault-A");
    assert!(app.pending.is_none());
}

#[test]
fn paste_never_sends_or_dispatches_editor_commands_in_any_mode() {
    for normal in [false, true] {
        let mut app = app();
        app.focus = Focus::Input;
        app.editor = Editor::new("PRIVATE DRAFT");
        if normal {
            app.key(code(CrosstermKeyCode::Esc));
            assert_eq!(app.editor.mode(), demi_editor::Mode::Normal);
            assert_eq!(app.focus, Focus::Input);
        }
        app.paste("%diINJECTED\r\n\u{1b}q");
        let pasted = "%diINJECTED\n\u{1b}q";
        assert_eq!(app.editor.text().replacen(pasted, "", 1), "PRIVATE DRAFT");
        assert!(!app.mutation_pending);
        assert!(!app.quit);
        app.requests = vec![text_request("A", "agent-a")];
        app.open_inbox();
        app.paste("[]x\r\n");
        assert!(app.inbox_editor.text().ends_with("[]x\n"));
        assert!(!app.mutation_pending);
    }
}

#[test]
fn ignored_input_keys_fall_through_shared_host_routing() {
    let mut app = app();
    app.focus = Focus::Input;
    app.key(code(CrosstermKeyCode::Esc));
    app.key(key(' '));
    assert!(app.leader);
    app.key(key('r'));
    assert_eq!(app.focus, Focus::Inbox);
}

#[test]
fn selected_option_40_and_selected_request_remain_visible_with_long_prompt_scroll() {
    let mut app = app();
    app.requests = (0..45).map(|i| request(&i.to_string(), "agent-a", json!({
        "type":"string", "enum": (0..45).map(|n| format!("option-{n:02}")).collect::<Vec<_>>()
    }))).collect();
    // Keep a prompt much taller than the viewport, independently of choices.
    if let RequestBody::Elicitation(ref mut elicitation) = app.requests[0].body {
        let mut wire = serde_json::to_value(&*elicitation).unwrap();
        wire["message"] = json!(
            (0..100)
                .map(|n| format!("prompt-{n:02}\n"))
                .collect::<String>()
        );
        *elicitation = serde_json::from_value(wire).unwrap();
    }
    app.open_inbox();
    for _ in 0..40 {
        app.key(key('j'));
    }
    let text = screen(&mut app, 110, 28);
    assert!(text.contains("› option-40"), "{text}");
    assert!(text.contains("prompt-00"));
    app.key(code(CrosstermKeyCode::PageDown));
    let text = screen(&mut app, 110, 28);
    assert!(text.contains("prompt-03"), "{text}");
    assert!(text.contains("› option-40"));
    app.key(code(CrosstermKeyCode::Enter));
    let Some(Work::Respond { response, .. }) = app.pending.take() else {
        panic!()
    };
    assert_eq!(
        serde_json::to_value(response).unwrap()["response"]["content"]["answer"],
        "option-40"
    );
    app.mutation_pending = false;
    for _ in 0..40 {
        app.key(key(']'));
    }
    let text = screen(&mut app, 110, 28);
    assert!(text.contains("question-40"), "{text}");
    assert!(app.inbox_scroll > 0);
}

#[test]
fn tree_page_moves_selection_and_narrow_switcher_shows_it() {
    let mut app = app();
    app.agents = (0..40).map(|n| row(&format!("agent-{n:02}"))).collect();
    app.selected = Some("agent-00".into());
    app.key(code(CrosstermKeyCode::PageDown));
    assert_eq!(app.selected, Some("agent-10".into()));
    let text = screen(&mut app, 110, 10);
    assert!(text.contains("agent-10"));
    assert!(app.tree_scroll > 0);
    let text = screen(&mut app, 35, 16);
    assert!(text.lines().next().unwrap().contains("agent-10"), "{text}");
    app.key(code(CrosstermKeyCode::PageUp));
    assert_eq!(app.selected, Some("agent-00".into()));
    // Room for three labels: the strip scrolls only when the selection leaves it.
    let first = |app: &mut App| screen(app, 60, 16).lines().next().unwrap().to_owned();
    assert!(first(&mut app).contains("inbox:0"));
    app.key(key('j'));
    app.key(key('j'));
    let line = first(&mut app);
    assert!(
        line.contains("agent-00") && line.contains("agent-02"),
        "{line}"
    );
    app.key(key('j'));
    let line = first(&mut app);
    assert!(
        !line.contains("agent-00") && line.contains("agent-03"),
        "{line}"
    );
    assert!(line.contains("inbox:0"), "{line}");
    app.key(key('k'));
    let line = first(&mut app);
    assert!(
        line.contains("agent-01") && line.contains("agent-03"),
        "{line}"
    );
    let column = line.find("agent-03").unwrap() as u16;
    app.mouse(
        MouseEventKind::Down(crossterm::event::MouseButton::Left),
        column,
        0,
    );
    assert_eq!(app.selected, Some("agent-03".into()));
}

struct FakeHost {
    events: Sender<&'static str>,
    snapshot_gate: Option<Receiver<()>>,
    send_gate: Option<Receiver<()>>,
    send_error: bool,
}
struct FakeJob {
    events: Sender<&'static str>,
    gate: Option<Receiver<()>>,
}
impl ActionJob for FakeJob {
    fn prepare(&mut self) -> Result<ForegroundAction, String> {
        self.events.send("prepare").unwrap();
        if let Some(gate) = self.gate.take() {
            let _ = gate.recv();
        }
        let events = self.events.clone();
        Ok(Box::new(move || {
            events.send("foreground").unwrap();
            Ok(())
        }))
    }
    fn finish(&mut self, result: Result<(), String>) -> Result<String, String> {
        self.events.send("finish").unwrap();
        result.map(|()| "lease retained".into())
    }
}
impl Host for FakeHost {
    fn snapshot(&mut self) -> Result<Snapshot, String> {
        self.events.send("snapshot").unwrap();
        if let Some(gate) = self.snapshot_gate.take() {
            gate.recv().unwrap();
        }
        Ok(Snapshot {
            agents: vec![row("agent-a"), row("agent-b")],
            ..Snapshot::default()
        })
    }
    fn hydrate(&mut self, _: &AgentId) -> Result<TranscriptResult, String> {
        Ok(TranscriptResult {
            entries: vec![],
            cursor: None,
        })
    }
    fn send(&mut self, _: &AgentId, _: String, _: SendMode) -> Result<(), String> {
        self.events.send("send").unwrap();
        if let Some(gate) = self.send_gate.take() {
            gate.recv().unwrap();
        }
        if self.send_error {
            Err("ambiguous transport failure".into())
        } else {
            Ok(())
        }
    }
    fn interrupt(&mut self, _: &AgentId) -> Result<(), String> {
        self.events.send("interrupt").unwrap();
        Ok(())
    }
    fn respond(&mut self, _: &RequestId, _: InteractionResponse) -> Result<(), String> {
        Ok(())
    }
    fn action(&mut self, _: HostAction) -> Result<Box<dyn ActionJob>, String> {
        Ok(Box::new(FakeJob {
            events: self.events.clone(),
            gate: self.send_gate.take(),
        }))
    }
}
fn pump_until(app: &mut App, worker: &Worker, predicate: impl Fn(&App) -> bool) {
    let end = Instant::now() + Duration::from_secs(3);
    while !predicate(app) {
        app.pump(worker);
        assert!(
            Instant::now() < end,
            "host did not complete: {}",
            app.status
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn async_pending_send_survives_poll_in_flight_and_cannot_be_duplicated() {
    let (events, rx) = mpsc::channel();
    let (release_snapshot, snapshot_gate) = mpsc::channel();
    let (release_send, send_gate) = mpsc::channel();
    let worker = Worker::start(FakeHost {
        events,
        snapshot_gate: Some(snapshot_gate),
        send_gate: Some(send_gate),
        send_error: false,
    })
    .unwrap();
    let mut app = App::default();
    app.pump(&worker);
    assert_eq!(rx.recv_timeout(Duration::from_secs(1)).unwrap(), "snapshot");
    app.selected = Some("agent-a".into());
    app.focus = Focus::Input;
    app.paste("original");
    app.key(code(CrosstermKeyCode::Enter));
    app.key(code(CrosstermKeyCode::Enter));
    assert_eq!(app.editor.text(), "original");
    release_snapshot.send(()).unwrap();
    pump_until(&mut app, &worker, |a| a.pending.is_none());
    assert_eq!(rx.recv_timeout(Duration::from_secs(1)).unwrap(), "send");
    app.paste(" new draft");
    app.key(code(CrosstermKeyCode::Enter));
    assert!(
        app.pending.is_none(),
        "duplicate queued while send in flight"
    );
    release_send.send(()).unwrap();
    pump_until(&mut app, &worker, |a| !a.mutation_pending);
    assert_eq!(app.editor.text(), "original new draft");
    assert!(!rx.try_iter().any(|e| e == "send"));
}

#[test]
fn only_confirmed_exact_draft_is_cleared_and_failures_are_not_retried() {
    for error in [false, true] {
        let (events, rx) = mpsc::channel();
        let worker = Worker::start(FakeHost {
            events,
            snapshot_gate: None,
            send_gate: None,
            send_error: error,
        })
        .unwrap();
        let mut app = app();
        app.focus = Focus::Input;
        app.paste("draft");
        app.key(code(CrosstermKeyCode::Enter));
        pump_until(&mut app, &worker, |a| !a.mutation_pending);
        assert_eq!(app.editor.text(), if error { "draft" } else { "" });
        for _ in 0..20 {
            app.pump(&worker);
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(rx.try_iter().filter(|e| *e == "send").count(), 1);
    }
}

#[test]
fn old_inbox_completion_does_not_clear_another_request_or_new_draft() {
    let mut app = app();
    app.requests = vec![text_request("A", "agent-a"), text_request("B", "agent-b")];
    app.open_inbox();
    let revision = app.inbox_revision;
    app.change_request(1);
    app.paste("B draft");
    let draft = app.inbox_editor.text();
    app.complete(Completion::Responded {
        id: "A".into(),
        revision,
        result: Ok(()),
    });
    assert_eq!(app.inbox_editor.text(), draft);
    let revision = app.inbox_revision;
    app.paste(" edited");
    app.complete(Completion::Responded {
        id: "B".into(),
        revision,
        result: Ok(()),
    });
    assert!(app.inbox_editor.text().ends_with(" edited"));
}

#[test]
fn focus_and_reconnect_reset_tail_follow_and_unchanged_refresh_stays_clean() {
    let (events, _rx) = mpsc::channel();
    let worker = Worker::start(FakeHost {
        events,
        snapshot_gate: None,
        send_gate: None,
        send_error: false,
    })
    .unwrap();
    let mut app = app();
    app.previous_transcript_max = 900;
    app.transcript.scroll = 50;
    app.transcript_agent = Some("agent-a".into());
    app.selected = Some("agent-b".into());
    app.pump(&worker);
    assert_eq!(app.previous_transcript_max, 0);
    assert_eq!(app.transcript.scroll, 0);
    app.previous_transcript_max = 900;
    app.apply_snapshot(Ok(Snapshot {
        agents: app.agents.clone(),
        reconnected: true,
        ..Snapshot::default()
    }));
    assert_eq!(app.previous_transcript_max, 0);
    app.dirty = false;
    app.apply_snapshot(Ok(Snapshot {
        agents: app.agents.clone(),
        ..Snapshot::default()
    }));
    assert!(!app.dirty);
    let transcript = TranscriptResult {
        entries: vec![],
        cursor: None,
    };
    app.complete(Completion::Hydrated(
        app.selected.clone().unwrap(),
        Ok(transcript.clone()),
    ));
    app.dirty = false;
    app.complete(Completion::Hydrated(
        app.selected.clone().unwrap(),
        Ok(transcript),
    ));
    assert!(!app.dirty);
}

/// Pumps until `until` holds for the host events seen; no foreground may run.
fn pump_events(
    app: &mut App,
    worker: &Worker,
    rx: &Receiver<&'static str>,
    seen: &mut Vec<&'static str>,
    until: impl Fn(&[&'static str]) -> bool,
) {
    let end = Instant::now() + Duration::from_secs(5);
    while !until(seen) {
        assert!(app.pump(worker).is_none(), "foreground before ready");
        seen.extend(rx.try_iter());
        assert!(Instant::now() < end, "{seen:?}: {}", app.status);
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn pending_attach_keeps_polling_lets_ctrl_c_interrupt_and_reports_the_outcome() {
    let (events, rx) = mpsc::channel();
    let (release, gate) = mpsc::channel();
    let worker = Worker::start(FakeHost {
        events,
        snapshot_gate: None,
        send_gate: Some(gate),
        send_error: false,
    })
    .unwrap();
    let mut app = app();
    app.start_action(HostAction::Attach("agent-a".into()));
    assert!(
        app.status
            .contains("waiting for agent-a's turn to settle — ctrl+c interrupts it"),
        "{}",
        app.status
    );
    let mut seen = Vec::new();
    pump_events(&mut app, &worker, &rx, &mut seen, |e| {
        e.contains(&"prepare")
    });
    let polls = |e: &[&str]| e.iter().filter(|e| **e == "snapshot").count();
    let before = polls(&seen);
    pump_events(&mut app, &worker, &rx, &mut seen, |e| {
        polls(e) >= before + 2
    });
    app.key(ctrl('c'));
    assert!(app.mutation_pending, "{}", app.status);
    pump_events(&mut app, &worker, &rx, &mut seen, |e| {
        e.contains(&"interrupt")
    });
    pump_until(&mut app, &worker, |a| !a.mutation_pending);
    assert!(app.status.starts_with("Interrupt sent"), "{}", app.status);
    assert!(app.exit_notice().unwrap().contains("demi attach agent-a"));
    release.send(()).unwrap();
    let end = Instant::now() + Duration::from_secs(5);
    let foreground = loop {
        if let Some(foreground) = app.pump(&worker) {
            break foreground;
        }
        assert!(Instant::now() < end, "attach never became ready");
        std::thread::sleep(Duration::from_millis(1));
    };
    foreground.done.send((foreground.action)()).unwrap();
    pump_until(&mut app, &worker, |a| a.action.is_none());
    assert_eq!(app.status, "lease retained");
    seen.extend(rx.try_iter());
    assert!(seen.contains(&"foreground") && seen.contains(&"finish"));
    assert!(app.exit_notice().is_none());
}

#[test]
fn q_quits_while_attach_prepare_waits() {
    let (events, rx) = mpsc::channel();
    let (_release, gate) = mpsc::channel();
    let worker = Worker::start(FakeHost {
        events,
        snapshot_gate: None,
        send_gate: Some(gate),
        send_error: false,
    })
    .unwrap();
    let mut app = app();
    app.start_action(HostAction::Attach("agent-a".into()));
    pump_until(&mut app, &worker, |a| {
        a.action.as_ref().is_some_and(|p| p.events.is_some())
    });
    assert!(rx.iter().any(|e| e == "prepare"));
    app.key(key('q'));
    assert!(app.quit);
    let notice = app.exit_notice().unwrap();
    assert!(notice.contains("releasing") && notice.contains("demi attach agent-a"));
}

fn agent(id: &str, lifecycle: Value, status: &str, extra: Value) -> AgentRow {
    let mut v = json!({"id":id,"name":id,"role":"worker","depth":0,"harness":"pi","cwd":"/tmp",
        "lifecycle":lifecycle,"status":status,"openRequests":0,"subagentsRunning":0});
    v.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    serde_json::from_value(v).unwrap()
}

fn usage(percent: f32, cost: f64) -> Value {
    json!({"usage":{"input":1,"output":1,"cacheRead":0,"cacheWrite":0,"costUsd":cost,"at":1,
        "context":{"window":200000,"percent":percent}}})
}

#[test]
fn tree_rows_preserve_names_selection_and_question_badges_under_metadata_pressure() {
    let running = json!({"state":"running"});
    let waiting = agent(
        "w3",
        running.clone(),
        "waiting_input",
        json!({"openRequests":1,"usage":usage(34.0, 1.23)["usage"].clone()}),
    );
    let mut app = App {
        agents: vec![row("w1"), row("w2"), waiting],
        selected: Some("w3".into()),
        connected: true,
        ..App::default()
    };
    for width in [100, 92] {
        let text = screen(&mut app, width, 28);
        let (row_index, line) = text
            .lines()
            .enumerate()
            .find(|(_, line)| line.starts_with("│") && line.contains("w3"))
            .expect("waiting worker name should remain visible in its tree row");
        assert!(
            line.contains("34%") && line.contains("$1.23") && line.contains("?1"),
            "{width} columns: {line}"
        );
        let mut terminal = Terminal::new(TestBackend::new(width, 28)).unwrap();
        terminal.draw(|frame| app.draw(frame)).unwrap();
        let name_column = line[..line.find("w3").unwrap()].chars().count() as u16;
        assert!(
            terminal.backend().buffer()[(name_column, row_index as u16)]
                .modifier
                .contains(Modifier::REVERSED),
            "selected name must retain its highlight at {width} columns: {line}"
        );
    }

    let tool_agent = agent(
        "w2",
        running,
        "tool",
        json!({"openRequests":1,"usage":usage(34.0, 1.23)["usage"].clone()}),
    );
    app.agents = vec![row("w1"), tool_agent, row("w3")];
    app.selected = Some("w2".into());
    app.transcript = TranscriptView::new(vec![demi_render::model::Item {
        id: 0,
        rev: 0,
        body: demi_render::model::ItemBody::Tool(demi_render::model::Tool {
            name: "functions.web_search".into(),
            kind: demi_render::model::ToolKind::Mcp,
            params: String::new(),
            status: demi_render::model::ToolStatus::Running,
            output: vec![],
            summary: None,
        }),
    }]);
    for width in [100, 92] {
        let text = screen(&mut app, width, 28);
        let line = text
            .lines()
            .find(|line| line.starts_with("│") && line.contains("w2"))
            .unwrap();
        assert!(
            line.contains("?1") && line.contains("34%") && line.contains("$1.23"),
            "{width} columns: {line}"
        );
    }
}

#[test]
fn tree_rows_keep_common_prefix_names_distinguishable_before_optional_metadata() {
    let mut app = App {
        agents: ["backend-impl", "backend-tests"]
            .into_iter()
            .map(|name| {
                agent(
                    name,
                    json!({"state":"running"}),
                    "waiting_input",
                    json!({"depth":1,"openRequests":1,"usage":usage(38.0, 1.23)["usage"].clone()}),
                )
            })
            .collect(),
        selected: Some("backend-tests".into()),
        connected: true,
        ..App::default()
    };
    for width in [92, 100, 120] {
        let text = screen(&mut app, width, 28);
        for name in ["backend-impl", "backend-tests"] {
            let line = text
                .lines()
                .find(|line| line.starts_with('│') && line.contains(name))
                .unwrap_or_else(|| panic!("{name} missing at {width} columns: {text}"));
            assert!(line.contains("?1"), "{width} columns: {line}");
        }
    }
}

#[test]
fn help_overlay_blocks_mouse_selection_and_transcript_scrolling() {
    let mut app = app();
    app.agents = vec![row("w1"), row("w2"), row("w3")];
    app.selected = Some("w2".into());
    screen(&mut app, 100, 28);
    app.help = true;
    let tree = app.tree_rect;
    let transcript = app.transcript_inner;
    app.transcript.scroll = 4;

    app.mouse(
        MouseEventKind::Down(crossterm::event::MouseButton::Left),
        tree.x + 2,
        tree.y + 3,
    );
    app.mouse(
        MouseEventKind::ScrollDown,
        transcript.x + 1,
        transcript.y + 1,
    );

    assert_eq!(app.selected, Some("w2".into()));
    assert_eq!(app.focus, Focus::Tree);
    assert_eq!(app.transcript.scroll, 4);

    app.requests = vec![text_request("A", "agent-a")];
    app.open_inbox();
    let draft = app.inbox_editor.text();
    app.paste("hidden paste");
    assert_eq!(app.inbox_editor.text(), draft);
}

#[test]
fn tree_rows_show_activity_context_cost_and_questions_in_natural_order() {
    let running = json!({"state":"running"});
    let mut app = App {
        agents: vec![
            agent("w10", running.clone(), "idle", usage(12.0, 0.5)),
            agent(
                "w2",
                running.clone(),
                "waiting_input",
                json!({"openRequests":2}),
            ),
            agent("w1", running.clone(), "tool", usage(34.4, 1.234)),
            agent("w3", json!({"state":"parked"}), "idle", usage(80.0, 12.5)),
        ],
        selected: Some("w1".into()),
        connected: true,
        ..App::default()
    };
    let names: Vec<_> = app
        .visible_agents()
        .iter()
        .map(|a| a.name.clone())
        .collect();
    assert_eq!(names, ["w1", "w2", "w3", "w10"]);
    let rows = |app: &mut App| -> Vec<String> {
        screen(app, 100, 10)
            .lines()
            .skip(1)
            .take(4)
            .map(|l| l.chars().take(33).collect::<String>())
            .collect()
    };
    let text = rows(&mut app);
    assert!(
        text[0].contains("w1") && text[0].contains("⚙ tool 34% $1.23"),
        "{text:?}"
    );
    assert!(text[1].contains("? waiting input ?2"), "{text:?}");
    assert!(text[2].contains("○ parked 80% $12"), "{text:?}");
    assert!(text[3].contains("○ idle 12% $0.50"), "{text:?}");
    assert!(!text.iter().any(|l| l.contains("running")), "{text:?}");
    // The focused agent's running tool replaces the bare "tool".
    app.transcript = TranscriptView::new(vec![demi_render::model::Item {
        id: 0,
        rev: 0,
        body: demi_render::model::ItemBody::Tool(demi_render::model::Tool {
            name: "bash".into(),
            kind: demi_render::model::ToolKind::Execute,
            params: "cargo test".into(),
            status: demi_render::model::ToolStatus::Running,
            output: vec![],
            summary: None,
        }),
    }]);
    assert!(rows(&mut app)[0].contains("⚙ bash 34%"));
    assert_eq!(natural_cmp("a02b", "a2c"), std::cmp::Ordering::Less);
    assert_eq!(natural_cmp("w9", "w10"), std::cmp::Ordering::Less);
}

#[test]
fn a_new_open_question_rings_once() {
    let mut app = app();
    let snapshot = |requests: Vec<InteractionRequest>| {
        Ok(Snapshot {
            agents: vec![row("agent-a"), row("agent-b")],
            requests,
            reconnected: false,
        })
    };
    // Questions already open when the TUI starts do not ring.
    app.apply_snapshot(snapshot(vec![text_request("A", "agent-a")]));
    assert!(!std::mem::take(&mut app.bell));
    app.apply_snapshot(snapshot(vec![text_request("A", "agent-a")]));
    assert!(!std::mem::take(&mut app.bell));
    app.apply_snapshot(snapshot(vec![
        text_request("A", "agent-a"),
        text_request("B", "agent-b"),
    ]));
    assert!(std::mem::take(&mut app.bell));
    app.apply_snapshot(Err("gone".into()));
    app.apply_snapshot(snapshot(vec![text_request("B", "agent-b")]));
    assert!(!std::mem::take(&mut app.bell));
}

#[test]
fn help_is_an_overlay_and_the_footer_offers_q_only_where_it_quits() {
    let mut app = app();
    let text = screen(&mut app, 100, 30);
    assert!(
        text.lines().last().unwrap().contains("? help · q quit"),
        "{text}"
    );
    app.key(code(CrosstermKeyCode::Tab));
    let text = screen(&mut app, 100, 30);
    assert!(!text.lines().last().unwrap().contains("q quit"), "{text}");
    app.key(key('?'));
    let text = screen(&mut app, 80, 24);
    for want in [
        "Keys",
        "ctrl+c",
        "alt+enter",
        "needing input",
        "Inbox",
        "alt+←/→",
    ] {
        assert!(text.contains(want), "{want}: {text}");
    }
    // Pane-local keys are swallowed until the overlay closes.
    app.key(key('i'));
    assert!(app.help && app.focus == Focus::Transcript);
    app.key(code(CrosstermKeyCode::Esc));
    assert!(!app.help);
    app.key(key(' '));
    app.key(key('?'));
    assert!(app.help);
    app.key(key('q'));
    assert!(!app.help && !app.quit);
    // The input box keeps `?` as text.
    app.key(key('i'));
    app.key(key('?'));
    assert!(!app.help && app.editor.text().ends_with('?'));
    let text = screen(&mut app, 100, 30);
    assert!(
        !text.lines().last().unwrap().ends_with("· ? help"),
        "{text}"
    );
    app.focus = Focus::Inbox;
    app.key(key('?'));
    assert!(app.help);
}

/// A light-terminal check: the whole screen, with every kind of transcript
/// row and the tree, keeps the terminal's own background. Set
/// `DEMI_SCREEN_DUMP=1` to print it.
#[test]
fn full_screen_uses_the_terminal_background_and_palette() {
    use demi_render::model::{Item, ItemBody, Tool, ToolKind, ToolOut, ToolStatus};
    let tool = |name: &str, kind, params: &str, status, output| {
        ItemBody::Tool(Tool {
            name: name.into(),
            kind,
            params: params.into(),
            status,
            output,
            summary: None,
        })
    };
    let old = "fn range(n: u32) -> Vec<u32> {\n    (0..=n).collect()\n}\n";
    let bodies = vec![
        ItemBody::User("Fix the off-by-one in range() and run the tests.".into()),
        ItemBody::Thinking {
            text: "The user mentions an off-by-one. Read the file, then fix the bound.".into(),
            redacted: false,
        },
        ItemBody::Assistant("Let me look at `src/range.rs` first.".into()),
        tool(
            "read",
            ToolKind::Read,
            "src/range.rs",
            ToolStatus::Done,
            vec![ToolOut::Text(old.into())],
        ),
        tool(
            "edit",
            ToolKind::Edit,
            "src/range.rs",
            ToolStatus::Done,
            vec![ToolOut::Diff {
                path: "src/range.rs".into(),
                old: Some(old.into()),
                new: old.replace("0..=n", "0..n"),
            }],
        ),
        tool(
            "bash",
            ToolKind::Execute,
            "cargo test",
            ToolStatus::Failed,
            vec![ToolOut::Terminal {
                text: "error[E0308]: mismatched types".into(),
                exit_code: Some(101),
            }],
        ),
        tool(
            "bash",
            ToolKind::Execute,
            "cargo test",
            ToolStatus::Running,
            vec![],
        ),
        ItemBody::Assistant("Fixed the **bound**; the build is running again.".into()),
    ];
    let running = json!({"state":"running"});
    let mut app = App {
        agents: vec![
            agent("director", running.clone(), "thinking", usage(41.0, 0.82)),
            agent("w2", running.clone(), "tool", usage(34.0, 0.31)),
            agent(
                "w10",
                running.clone(),
                "waiting_input",
                json!({"openRequests":1}),
            ),
            agent("w3", json!({"state":"parked"}), "idle", usage(12.0, 0.05)),
        ],
        selected: Some("w2".into()),
        connected: true,
        transcript: TranscriptView::new(
            bodies
                .into_iter()
                .enumerate()
                .map(|(i, body)| Item {
                    id: i as u64,
                    rev: 0,
                    body,
                })
                .collect(),
        ),
        ..App::default()
    };
    app.transcript.expanded.insert(4);
    app.transcript.focused = Some(5);
    app.status = "Connected".into();
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    terminal.draw(|f| app.draw(f)).unwrap();
    let buffer = terminal.backend().buffer();
    let text = screen(&mut app, 100, 30);
    if std::env::var_os("DEMI_SCREEN_DUMP").is_some() {
        println!("{text}");
    }
    for want in [
        "› Fix the off-by-one",
        "thinking The user mentions",
        "edit ✓ src/range.rs → +1 -1",
        "- ",
        "+ ",
        "w2",
        "⚙ bash 34% $0.31",
    ] {
        assert!(text.contains(want), "{want}: {text}");
    }
    for cell in buffer.content() {
        assert_eq!(cell.bg, Color::Reset, "background on {:?}", cell.symbol());
        assert!(
            !matches!(cell.fg, Color::Rgb(..)),
            "RGB on {:?}",
            cell.symbol()
        );
    }
}
