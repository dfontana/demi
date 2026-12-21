use super::*;
use crate::app::OperationError;
use crate::app::host::Snapshot;
use crate::app::message::RecoveryOrigin;
use crate::worker::{ChatStateRequest, Work, Worker};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton::Left, MouseEventKind};
use demi_protocol::acp::{ContentBlock, ContentChunk, MessageId, SessionUpdate, TextContent};
use demi_protocol::agent::{AgentRow, ReportOutcome};
use demi_protocol::chat::{
    ChatBlockKind, ChatBlockState, ChatLeadLink, ChatLeadState, ChatStateV2 as ChatState,
    SetChatBlockSeenParams,
};
use demi_protocol::event::TranscriptEntry;
use demi_protocol::ids::Timestamp;
use demi_protocol::project::{LeadReply, LeadReplyHistoryItem};
use demi_protocol::transcript::Transcript;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::layout::{Position, Rect};
use serde_json::json;
use std::sync::mpsc;

fn row(id: &str, parent: Option<&str>) -> AgentRow {
    serde_json::from_value(json!({
        "id": id, "name": id, "role": if parent.is_none() { "director" } else { "worker" },
        "parentId": parent, "depth": if id == "deep" { 2 } else { usize::from(parent.is_some()) },
        "harness": "pi", "cwd": "/tmp", "lifecycle": {"state":"running"},
        "status": "idle", "openRequests": 0
    }))
    .unwrap()
}

fn reply(turn: u64, id: &str, source: Option<&str>, text: &str, truncated: bool) -> LeadReply {
    serde_json::from_value(json!({
        "id": id, "result": {"id":"lead", "name":"lead", "turn":turn, "status":"done",
        "sourceMessageId": source, "text": text, "truncated": truncated, "settledAt": 5}
    }))
    .unwrap()
}

fn entry(id: &str, text: &str) -> TranscriptEntry {
    TranscriptEntry {
        at: Timestamp(5),
        update: SessionUpdate::AgentMessageChunk(
            ContentChunk::new(ContentBlock::Text(TextContent::new(text)))
                .message_id(MessageId::new(id)),
        ),
    }
}

fn key(app: &mut App, code: KeyCode) {
    app.key(KeyEvent::new(code, KeyModifiers::NONE));
}

fn rich_app(selected: &str) -> App {
    let mut app = App::default();
    app.link.state = Link::Up;
    app.apply_snapshot(Ok(Snapshot {
        agents: vec![
            row("root", None),
            row("lead", Some("root")),
            row("deep", Some("lead")),
        ],
        primary_director_id: Some("root".into()),
        ..Snapshot::default()
    }));
    app.selected = Some(selected.into());
    app.focus = Focus::Transcript;
    app.sync_editor_agent();
    app.transcript.agent = app.selected.clone();
    app.transcript.hydration = Hydration::Ready(None);
    app
}

fn with_entries(app: &mut App, entries: Vec<TranscriptEntry>) {
    app.transcript.model = Transcript::from_entries(entries);
    app.transcript.reset_entries();
    app.rebuild_chat_keys();
}

fn draw(app: &mut App, width: u16, height: u16) -> String {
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

fn painted_marker(app: &mut App, item: u64, word: &str) -> Position {
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal.draw(|frame| app.draw(frame)).unwrap();
    let inner = app.hit_rects.transcript_inner;
    let view = &app.transcript.view;
    let row = view.item_start(item).unwrap() - view.scroll;
    assert!(row < usize::from(inner.height));
    let y = inner.y + row as u16;
    let buffer = terminal.backend().buffer();
    let x = (inner.x..inner.right())
        .find(|&x| buffer[(x, y)].symbol() == word)
        .expect("fold arrow visible on the heading");
    Position::new(x, y)
}

fn pointer(app: &mut App, kind: MouseEventKind, at: Position) {
    app.mouse(kind, at.x, at.y);
}

fn assert_no_chat_write(app: &mut App) {
    assert!(!matches!(app.chat_work(), Some(Work::SetChatBlockSeen(_))));
}

fn chat_request(app: &mut App) -> ChatStateRequest {
    let Some(Work::ChatState(request)) = app.chat_work() else {
        panic!("expected chat state");
    };
    request
}

fn answer(request: &ChatStateRequest, replies: Vec<LeadReply>) -> ChatState {
    let blocks = request
        .params
        .keys
        .iter()
        .map(|key| {
            let reply = replies.iter().find(|reply| match key.kind {
                ChatBlockKind::Assistant => {
                    reply.result.source_message_id.as_ref() == Some(&key.id)
                }
                ChatBlockKind::Settlement => key.id == reply.id.0,
                _ => false,
            });
            ChatBlockState {
                key: key.clone(),
                seen: None,
                link: reply.map(|reply| ChatLeadLink {
                    id: reply.id.clone(),
                    turn: reply.result.turn,
                    passive_text: (key.kind == ChatBlockKind::Assistant && !reply.result.truncated)
                        .then(|| reply.result.text.clone()),
                    report_outcome: None,
                }),
            }
        })
        .collect();
    let lead = (request.params.id == "lead".into()).then(|| ChatLeadState {
        root_id: "root".into(),
        through_turn: replies
            .iter()
            .map(|r| r.result.turn)
            .max()
            .unwrap_or_default(),
        recent: replies
            .into_iter()
            .map(|reply| LeadReplyHistoryItem { reply, seen: false })
            .collect(),
    });
    ChatState {
        all_activity: false,
        blocks,
        topic_links: Vec::new(),
        lead,
    }
}

fn chat_baseline(
    app: &mut App,
    request: ChatStateRequest,
    replies: Vec<LeadReply>,
    all_activity: bool,
) {
    let mut state = answer(&request, replies);
    state.all_activity = all_activity;
    app.chat_state_loaded(request, Ok(state));
}

fn load_unseen(app: &mut App, replies: Vec<LeadReply>) {
    let request = chat_request(app);
    chat_baseline(app, request, replies.clone(), false);
    if let Some(Work::ChatState(request)) = app.chat_work() {
        // Confirm fallback keys requested by the first response independently.
        chat_baseline(app, request, replies, false);
    }
}

fn select_latest(app: &mut App) {
    let _ = draw(app, 80, 24);
    key(app, KeyCode::Char(','));
    let _ = draw(app, 80, 24);
}

fn explicit(app: &mut App) -> SetChatBlockSeenParams {
    key(app, KeyCode::Enter);
    let Some(Work::SetChatBlockSeen(action)) = app.chat_work() else {
        panic!("expected exact explicit write");
    };
    action
}

#[test]
fn quiet_hides_only_a_confirmed_report_header_without_changing_the_transcript() {
    let mut app = rich_app("lead");
    let report = "Outcome: complete\n\nVerified report body";
    with_entries(
        &mut app,
        vec![
            entry("report", report),
            entry("other", "Outcome: complete\n\nUnverified opening line"),
        ],
    );
    let request = chat_request(&mut app);
    let mut state = answer(
        &request,
        vec![reply(1, "report-id", Some("report"), report, false)],
    );
    let exact = state
        .blocks
        .iter_mut()
        .find(|block| block.key.id == "report")
        .unwrap();
    exact.link.as_mut().unwrap().report_outcome = Some(ReportOutcome::Complete);
    app.chat_state_loaded(request, Ok(state));
    let quiet = draw(&mut app, 54, 28);
    assert_eq!(quiet.matches("Outcome: complete").count(), 1, "{quiet}");
    assert!(quiet.contains("Verified report body") && quiet.contains("Unverified opening line"));
    let SessionUpdate::AgentMessageChunk(chunk) = &app.transcript.model.entries()[0].update else {
        panic!("expected original message");
    };
    assert!(matches!(&chunk.content, ContentBlock::Text(content) if content.text == report));

    let mode = |all_activity| demi_protocol::chat::SetChatPresentationParams {
        id: "lead".into(),
        all_activity,
    };
    app.chat_presentation_done(mode(true), Ok(()));
    let all = draw(&mut app, 54, 28);
    assert_eq!(all.matches("Outcome: complete").count(), 2, "{all}");
    app.chat_presentation_done(mode(false), Ok(()));
    let request = chat_request(&mut app);
    app.chat_state_loaded(request, Err("unavailable".into()));
    let unconfirmed = draw(&mut app, 54, 28);
    assert_eq!(
        unconfirmed.matches("Outcome: complete").count(),
        2,
        "{unconfirmed}"
    );
}

#[test]
fn quiet_indexed_fallback_requires_its_own_receipt_before_hiding_a_report_header() {
    let mut app = rich_app("lead");
    with_entries(&mut app, vec![entry("other", "Ordinary follow-up")]);
    let text = "Outcome: blocked\n\nWaiting on external input";
    let older = reply(1, "fallback", Some("out-of-page"), text, false);
    let request = chat_request(&mut app);
    chat_baseline(&mut app, request, vec![older.clone()], false);
    let raw = draw(&mut app, 54, 28);
    assert!(raw.contains("Outcome: blocked"), "{raw}");
    let request = chat_request(&mut app);
    let mut state = answer(&request, vec![older]);
    let fallback = state
        .blocks
        .iter_mut()
        .find(|block| block.key.kind == ChatBlockKind::Settlement)
        .unwrap();
    fallback.link.as_mut().unwrap().report_outcome = Some(ReportOutcome::Blocked);
    app.chat_state_loaded(request, Ok(state));
    let quiet = draw(&mut app, 54, 28);
    assert!(
        !quiet.contains("Outcome: blocked") && quiet.contains("Waiting on external input"),
        "{quiet}"
    );
}

#[test]
fn block_steps_paint_the_heading_first_even_after_reflow_and_at_the_tail() {
    for all in [false, true] {
        let mut app = rich_app("root");
        with_entries(
            &mut app,
            vec![
                entry("one", &"earlier words ".repeat(60)),
                entry(
                    "two",
                    &format!("Tall body begins {}", "wrapped words ".repeat(160)),
                ),
                entry("three", "Final short reply"),
            ],
        );
        let request = chat_request(&mut app);
        chat_baseline(&mut app, request, vec![], all);
        let top = |app: &mut App, width, id, body: &str| {
            let screen = draw(app, width, 20);
            let y = usize::from(app.hit_rects.transcript_inner.y);
            let view = &app.transcript.view;
            assert_eq!(view.focused, Some(id));
            assert_eq!(view.chat_heading_row(id), Some(view.scroll));
            assert!(screen.lines().nth(y).unwrap().contains("▾"), "{screen}");
            assert!(
                screen.lines().nth(y + 1).unwrap().contains(body),
                "{screen}"
            );
        };
        draw(&mut app, 80, 20);
        key(&mut app, KeyCode::Char(','));
        top(&mut app, 80, 2, "Final short reply");
        key(&mut app, KeyCode::Char(','));
        top(&mut app, 80, 1, "Tall body begins");
        top(&mut app, 48, 1, "Tall body begins");
        key(&mut app, KeyCode::Char(','));
        top(&mut app, 48, 0, "earlier words");
        key(&mut app, KeyCode::Char('.'));
        top(&mut app, 48, 1, "Tall body begins");
        let heading = app.transcript.view.scroll;
        key(&mut app, KeyCode::Down);
        draw(&mut app, 48, 20);
        assert_eq!(app.transcript.view.scroll, heading + 1);
        let pane = app.hit_rects.transcript_inner;
        pointer(
            &mut app,
            MouseEventKind::ScrollDown,
            Position::new(pane.x, pane.y),
        );
        draw(&mut app, 48, 20);
        assert!(app.transcript.view.scroll > heading + 1);
        key(&mut app, KeyCode::Char('.'));
        top(&mut app, 48, 2, "Final short reply");
        top(&mut app, 80, 2, "Final short reply");
        key(&mut app, KeyCode::Char('.'));
        top(&mut app, 80, 2, "Final short reply");
        let last = app.transcript.view.scroll;
        key(&mut app, KeyCode::Up);
        draw(&mut app, 80, 20);
        assert_eq!(app.transcript.view.scroll, last - 1);
        key(&mut app, KeyCode::Down);
        top(&mut app, 80, 2, "Final short reply");
        for c in [' ', 'c', 'l'] {
            key(&mut app, KeyCode::Char(c));
        }
        draw(&mut app, 80, 20);
        assert_eq!(app.transcript.view.focused, None);
        assert_eq!(app.transcript.view.scroll, app.transcript.previous_max);
        assert_no_chat_write(&mut app);
    }
}

#[test]
fn focused_reply_and_layout_do_not_queue_passive_work() {
    let mut app = rich_app("lead");
    with_entries(
        &mut app,
        vec![entry("message", "Café 結果: complete answer.")],
    );
    let exact = reply(
        1,
        "exact",
        Some("message"),
        "Café 結果: complete answer.",
        false,
    );
    load_unseen(&mut app, vec![exact]);
    for (width, height) in [(40, 22), (54, 28), (80, 24), (120, 24)] {
        for focus in [Focus::Transcript, Focus::Input] {
            app.focus = focus;
            let contents = draw(&mut app, width, height);
            assert!(contents.contains("▾ lead"), "{contents}");
            assert!(!contents.contains("New ·") && !contents.contains("• lead"));
            assert!(app.chat_work().is_none(), "paint must never write");
        }
    }
}

#[test]
fn recent_page_alone_is_not_unique_source_evidence() {
    let mut app = rich_app("lead");
    with_entries(&mut app, vec![entry("message", "Short answer")]);
    let request = chat_request(&mut app);
    let mut state = answer(
        &request,
        vec![reply(
            35,
            "recent-only",
            Some("message"),
            "Short answer",
            false,
        )],
    );
    state.blocks[0].link = None; // Another settlement may exist outside the recent page.
    app.chat_state_loaded(request, Ok(state));
    assert!(draw(&mut app, 80, 24).contains("Short answer"));
    assert_no_chat_write(&mut app);
    select_latest(&mut app);
    assert!(explicit(&mut app).lead_receipt.is_none());
}

#[test]
fn a_failed_load_and_an_earlier_visit_do_not_confirm_the_current_message() {
    let mut app = rich_app("lead");
    with_entries(&mut app, vec![entry("message", "Complete answer")]);
    let previous = chat_request(&mut app);
    app.reset_chat();
    app.rebuild_chat_keys();
    let current = chat_request(&mut app);
    app.chat_state_loaded(current, Err("read failed".into()));
    chat_baseline(
        &mut app,
        previous,
        vec![reply(
            1,
            "settlement",
            Some("message"),
            "Complete answer",
            false,
        )],
        false,
    );
    draw(&mut app, 80, 24);
    select_latest(&mut app);
    key(&mut app, KeyCode::Enter);
    assert_no_chat_write(&mut app);
}

#[test]
fn mixed_query_uses_only_the_proof_returned_for_each_exact_key() {
    for linked in [false, true] {
        let mut app = rich_app("lead");
        with_entries(&mut app, vec![entry("message", "Complete answer")]);
        let mut request = chat_request(&mut app);
        request.params.keys.push(demi_protocol::chat::ChatBlockKey {
            kind: ChatBlockKind::Settlement,
            id: "settlement".into(),
        });
        let mut state = answer(
            &request,
            vec![reply(
                1,
                "settlement",
                Some("message"),
                "Complete answer",
                false,
            )],
        );
        if !linked {
            state.blocks[0].link = None;
        }
        app.chat_state_loaded(request, Ok(state));
        draw(&mut app, 80, 24);
        select_latest(&mut app);
        assert_eq!(
            explicit(&mut app).lead_receipt,
            linked.then(|| "settlement".into())
        );
    }
}

#[test]
fn changed_snapshot_invalidates_an_unrequested_page_even_if_recent_is_identical() {
    let exact = reply(1, "settlement", Some("message"), "Complete answer", false);
    let mut app = rich_app("lead");
    let mut entries = (0..demi_protocol::chat::MAX_CHAT_KEYS)
        .map(|n| entry(&format!("earlier-{n:02}"), "Previous answer"))
        .collect::<Vec<_>>();
    entries.push(entry("message", "Complete answer"));
    with_entries(&mut app, entries);
    for _ in 0..2 {
        let request = chat_request(&mut app);
        chat_baseline(&mut app, request, vec![exact.clone()], false);
    }
    draw(&mut app, 80, 24);
    app.refresh_chat();
    let request = chat_request(&mut app);
    assert!(!request.params.keys.iter().any(|key| key.id == "message"));
    let mut state = answer(&request, vec![exact.clone()]);
    state.lead.as_mut().unwrap().through_turn = 99;
    app.chat_state_loaded(request, Ok(state));
    draw(&mut app, 80, 24);
    select_latest(&mut app);
    assert!(
        app.pending_heading().is_some(),
        "no stale explicit intent either"
    );

    let request = chat_request(&mut app);
    assert_eq!(request.params.keys[0].id, "message");
    let mut state = answer(&request, vec![exact]);
    state.lead.as_mut().unwrap().through_turn = 99;
    state.blocks[0].link = None;
    app.chat_state_loaded(request, Ok(state));
    draw(&mut app, 80, 24);
    assert!(explicit(&mut app).lead_receipt.is_none());
}

#[test]
fn failed_or_incomplete_refresh_preserves_no_authority_from_the_previous_frame() {
    for failed in [true, false] {
        let mut app = rich_app("lead");
        with_entries(&mut app, vec![entry("message", "Complete answer")]);
        let exact = reply(1, "settlement", Some("message"), "Complete answer", false);
        load_unseen(&mut app, vec![exact.clone()]);
        app.refresh_chat();
        let request = chat_request(&mut app);
        draw(&mut app, 80, 24);
        let mut state = answer(&request, vec![exact]);
        state.blocks.clear();
        let result = if failed {
            Err("not available".into())
        } else {
            Ok(state)
        };
        app.chat_state_loaded(request, result);
        select_latest(&mut app);
        assert!(app.pending_heading().is_some());
        key(&mut app, KeyCode::Enter);
        assert_no_chat_write(&mut app);
    }
}

#[test]
fn early_enter_requires_a_new_action_on_the_confirmed_heading() {
    use ratatui::style::Modifier;
    let mut app = rich_app("root");
    with_entries(&mut app, vec![entry("exact", "A paged reply")]);
    let request = chat_request(&mut app);
    select_latest(&mut app);

    let heading = |app: &mut App| {
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal.draw(|frame| app.draw(frame)).unwrap();
        let view = &app.transcript.view;
        let inner = app.hit_rects.transcript_inner;
        let y =
            inner.y + (view.chat_heading_row(view.focused.unwrap()).unwrap() - view.scroll) as u16;
        let buffer = terminal.backend().buffer();
        let x = (inner.x..inner.right())
            .find(|&x| buffer[(x, y)].symbol() == "▾")
            .unwrap();
        ((x - inner.x, y - inner.y), buffer[(x, y)].modifier)
    };
    let (before, pending) = heading(&mut app);
    key(&mut app, KeyCode::Enter);
    let refresh = chat_request(&mut app); // refresh, never an optimistic write
    chat_baseline(&mut app, request, vec![], false);
    chat_baseline(&mut app, refresh, vec![], false);
    let (after, confirmed) = heading(&mut app);
    assert_eq!(before, after);
    assert_no_chat_write(&mut app);
    assert!(!pending.contains(Modifier::REVERSED));
    assert!(pending.contains(Modifier::UNDERLINED));
    assert!(confirmed.contains(Modifier::REVERSED));
    let params = explicit(&mut app);
    assert!(params.seen);
    assert_eq!(params.key.id, "exact");
    assert_eq!(params.key.kind, ChatBlockKind::Assistant);
    assert_no_chat_write(&mut app);
}

#[test]
fn explicit_fold_applies_after_confirmation_and_can_expand_after_blur() {
    let mut app = rich_app("lead");
    with_entries(&mut app, vec![entry("message", "Complete answer")]);
    load_unseen(
        &mut app,
        vec![reply(
            1,
            "settlement",
            Some("message"),
            "Complete answer",
            false,
        )],
    );
    select_latest(&mut app);
    let params = explicit(&mut app);
    assert!(params.seen);
    assert_eq!(params.key.kind, ChatBlockKind::Assistant);
    assert_eq!(params.key.id, "message");
    assert_eq!(params.lead_receipt, Some("settlement".into()));
    assert!(
        draw(&mut app, 80, 24).contains("Complete answer"),
        "not folded optimistically"
    );
    app.project_terminal_focus(false);
    app.chat_seen_done(params, Ok(()));
    assert!(!draw(&mut app, 80, 24).contains("Complete answer"));
    app.project_terminal_focus(true);
    draw(&mut app, 80, 24);
    let params = explicit(&mut app);
    assert!(!params.seen);
    app.chat_seen_done(params, Ok(()));
    assert!(draw(&mut app, 80, 24).contains("Complete answer"));
    draw(&mut app, 80, 24);
    assert_no_chat_write(&mut app);
}

#[test]
fn painted_marker_click_from_composer_targets_its_exact_block_and_receipt() {
    let mut app = rich_app("lead");
    with_entries(
        &mut app,
        vec![
            entry("first", "First answer"),
            entry("second", "Second answer"),
        ],
    );
    load_unseen(
        &mut app,
        vec![
            reply(1, "one", Some("first"), "First answer", false),
            reply(2, "two", Some("second"), "Second answer", false),
        ],
    );
    app.focus = Focus::Input;
    app.transcript.view.focused = Some(1);
    app.editor.paste("unfinished draft");
    let marker = painted_marker(&mut app, 0, "▾");
    pointer(&mut app, MouseEventKind::Down(Left), marker);
    assert_eq!(app.focus, Focus::Input);
    assert_no_chat_write(&mut app);
    // The event loop may draw another identical frame while the button is held.
    assert_eq!(painted_marker(&mut app, 0, "▾"), marker);
    pointer(&mut app, MouseEventKind::Up(Left), marker);
    // A busy worker can leave the exact request queued through another repaint.
    assert_eq!(painted_marker(&mut app, 0, "▾"), marker);
    let Some(Work::SetChatBlockSeen(read)) = app.chat_work() else {
        panic!("expected the marker's exact durable collapse request");
    };
    assert_eq!(app.focus, Focus::Transcript);
    assert_eq!(app.transcript.view.focused, Some(0));
    assert_eq!(app.editor.text(), "unfinished draft");
    assert_eq!(read.id, "lead".into());
    assert_eq!(read.key.kind, ChatBlockKind::Assistant);
    assert_eq!(read.key.id, "first");
    assert_eq!(read.lead_receipt, Some("one".into()));
    assert!(read.seen);
    assert!(draw(&mut app, 80, 24).contains("First answer"));
    app.chat_seen_done(read.clone(), Ok(()));
    let marker = painted_marker(&mut app, 0, "▸");
    assert!(!draw(&mut app, 80, 24).contains("First answer"));
    pointer(&mut app, MouseEventKind::Down(Left), marker);
    pointer(&mut app, MouseEventKind::Up(Left), marker);
    let Some(Work::SetChatBlockSeen(unread)) = app.chat_work() else {
        panic!("expected the marker's exact durable expand request");
    };
    assert_eq!(
        unread,
        SetChatBlockSeenParams {
            seen: false,
            ..read
        }
    );
    app.chat_seen_done(unread, Ok(()));
    assert!(draw(&mut app, 80, 24).contains("First answer"));
}

#[test]
fn painted_marker_drag_and_adjacent_heading_do_not_write() {
    let mut app = rich_app("deep");
    with_entries(&mut app, vec![entry("message", "Body containing ▾")]);
    load_unseen(&mut app, vec![]);
    let marker = painted_marker(&mut app, 0, "▾");
    let heading = Position::new(marker.x + 2, marker.y);
    pointer(&mut app, MouseEventKind::Down(Left), marker);
    pointer(&mut app, MouseEventKind::Drag(Left), heading);
    pointer(&mut app, MouseEventKind::Up(Left), marker);
    assert_no_chat_write(&mut app);
    pointer(&mut app, MouseEventKind::Down(Left), heading);
    pointer(&mut app, MouseEventKind::Up(Left), heading);
    assert_eq!(app.transcript.view.focused, Some(0));
    assert_no_chat_write(&mut app);
    assert!(draw(&mut app, 80, 24).contains("Body containing ▾"));
    assert!(
        explicit(&mut app).seen,
        "existing Enter action remains available"
    );
}

#[test]
fn painted_marker_press_is_not_retargeted_after_exact_receipt_changes() {
    let mut app = rich_app("lead");
    with_entries(&mut app, vec![entry("message", "Same answer")]);
    load_unseen(
        &mut app,
        vec![reply(1, "one", Some("message"), "Same answer", false)],
    );
    let marker = painted_marker(&mut app, 0, "▾");
    pointer(&mut app, MouseEventKind::Down(Left), marker);
    app.refresh_chat();
    load_unseen(
        &mut app,
        vec![reply(2, "two", Some("message"), "Same answer", false)],
    );
    assert_eq!(painted_marker(&mut app, 0, "▾"), marker);
    pointer(&mut app, MouseEventKind::Up(Left), marker);
    assert_no_chat_write(&mut app);
    pointer(&mut app, MouseEventKind::Down(Left), marker);
    pointer(&mut app, MouseEventKind::Up(Left), marker);
    let Some(Work::SetChatBlockSeen(read)) = app.chat_work() else {
        panic!("expected fresh click to target the newly painted receipt");
    };
    assert_eq!(read.lead_receipt, Some("two".into()));
}

#[test]
fn queued_painted_marker_does_not_revive_after_layout_invalidation() {
    let mut app = rich_app("lead");
    with_entries(&mut app, vec![entry("message", "Same answer")]);
    load_unseen(
        &mut app,
        vec![reply(1, "one", Some("message"), "Same answer", false)],
    );
    let marker = painted_marker(&mut app, 0, "▾");
    pointer(&mut app, MouseEventKind::Down(Left), marker);
    pointer(&mut app, MouseEventKind::Up(Left), marker);
    // History evidence can invalidate paint while the request is still queued.
    // Even if the same word/params reappear, only a new click can request it.
    app.note_project_gap(&"lead".into());
    assert_eq!(painted_marker(&mut app, 0, "▾"), marker);
    assert_no_chat_write(&mut app);
}

#[test]
fn painted_marker_requires_uninterrupted_focus_and_unobscured_layout() {
    let mut app = rich_app("deep");
    with_entries(&mut app, vec![entry("message", "Body")]);
    load_unseen(&mut app, vec![]);
    let marker = painted_marker(&mut app, 0, "▾");
    pointer(&mut app, MouseEventKind::Down(Left), marker);
    app.project_terminal_focus(false);
    app.project_terminal_focus(true);
    painted_marker(&mut app, 0, "▾");
    pointer(&mut app, MouseEventKind::Up(Left), marker);
    assert_no_chat_write(&mut app);

    pointer(&mut app, MouseEventKind::Down(Left), marker);
    app.terminal_resized();
    draw(&mut app, 64, 20);
    pointer(&mut app, MouseEventKind::Up(Left), marker);
    assert_no_chat_write(&mut app);

    let marker = painted_marker(&mut app, 0, "▾");
    pointer(&mut app, MouseEventKind::Down(Left), marker);
    app.hit_rects.slash_popup = Some((Rect::new(marker.x, marker.y, 6, 1), 0));
    pointer(&mut app, MouseEventKind::Up(Left), marker);
    assert_no_chat_write(&mut app);

    let marker = painted_marker(&mut app, 0, "▾");
    pointer(&mut app, MouseEventKind::Down(Left), marker);
    app.help = true;
    pointer(&mut app, MouseEventKind::Up(Left), marker);
    app.help = false;
    painted_marker(&mut app, 0, "▾");
    pointer(&mut app, MouseEventKind::Up(Left), marker);
    assert_no_chat_write(&mut app);
}

#[test]
fn reaped_child_keeps_its_fold_but_cannot_reuse_stale_marker_paint() {
    use demi_protocol::acp::{ToolCall, ToolCallContent, ToolCallStatus};
    use demi_protocol::meta::{DemiMeta, ProjectResultProvenance};

    let mut tool = ToolCall::new("wait-call", "wait")
        .name("wait")
        .status(ToolCallStatus::Completed)
        .content(vec![ToolCallContent::from(ContentBlock::Text(
            TextContent::new("Child result body"),
        ))]);
    DemiMeta {
        project_result: Some(ProjectResultProvenance {
            root_id: "lead".into(),
            lead_id: "deep".into(),
        }),
        ..Default::default()
    }
    .write(&mut tool.meta);
    let mut app = rich_app("lead");
    with_entries(
        &mut app,
        vec![TranscriptEntry {
            at: Timestamp(2),
            update: SessionUpdate::ToolCall(tool),
        }],
    );
    let request = chat_request(&mut app);
    let mut state = answer(&request, vec![]);
    assert_eq!(state.blocks[0].key.kind, ChatBlockKind::ChildTool);
    state.blocks[0].seen = Some(true);
    app.chat_state_loaded(request, Ok(state));
    let marker = painted_marker(&mut app, 0, "▸");
    pointer(&mut app, MouseEventKind::Down(Left), marker);
    app.apply_snapshot(Ok(Snapshot {
        agents: vec![row("root", None), row("lead", Some("root"))],
        primary_director_id: Some("root".into()),
        ..Snapshot::default()
    }));
    pointer(&mut app, MouseEventKind::Up(Left), marker);
    assert_no_chat_write(&mut app);
    assert_eq!(app.chat.keys[&0].id, "wait-call");
    let text = draw(&mut app, 80, 24);
    assert!(
        text.contains("▸ Child deep") && !text.contains("Child result body"),
        "{text}"
    );
    let marker = painted_marker(&mut app, 0, "▸");
    pointer(&mut app, MouseEventKind::Down(Left), marker);
    pointer(&mut app, MouseEventKind::Up(Left), marker);
    let Some(Work::SetChatBlockSeen(params)) = app.chat_work() else {
        panic!("newly painted marker must toggle the same historical fold");
    };
    assert_eq!(params.id, AgentId::from("lead"));
    assert_eq!(params.key, app.chat.keys[&0]);
    assert!(!params.seen);
    assert_eq!(params.lead_receipt, None);
}

#[test]
fn chat_header_names_the_current_mode_after_a_preference_change() {
    for selected in ["root", "lead"] {
        let mut app = rich_app(selected);
        app.refresh_chat();
        let request = chat_request(&mut app);
        chat_baseline(&mut app, request, vec![], false);

        for label in ["Quiet", "All"] {
            let contents = draw(&mut app, 110, 24);
            let mut rows = contents.lines();
            let nav = rows.next().unwrap();
            if selected == "root" {
                assert!(nav.contains(" General ▾ "), "{contents}");
            }
            let address = rows.next().unwrap();
            assert!(address.starts_with(&format!("To {selected}")), "{contents}");
            assert!(address.trim_end().ends_with(label), "{contents}");

            key(&mut app, KeyCode::Char(' '));
            key(&mut app, KeyCode::Char('v'));
            let Some(Work::SetChatPresentation(view)) = app.chat_work() else {
                panic!("expected view update");
            };
            assert_eq!(view.id, selected.into());
            app.chat_presentation_done(view, Ok(()));
        }
    }
}

#[test]
fn composer_presentation_keeps_draft_history_and_transcript_reading_state() {
    let mut app = rich_app("deep");
    with_entries(&mut app, vec![entry("message", "Nested agent answer")]);
    let request = chat_request(&mut app);
    chat_baseline(&mut app, request, vec![], false);
    select_latest(&mut app);
    let mark = explicit(&mut app);
    assert_eq!(mark.id, "deep".into());
    assert_eq!(mark.lead_receipt, None);
    app.chat_seen_done(mark, Ok(()));
    draw(&mut app, 80, 24);
    app.history
        .insert("deep".into(), vec!["Recalled prompt".into()]);
    key(&mut app, KeyCode::Char('i'));
    key(&mut app, KeyCode::Up);
    key(&mut app, KeyCode::Left);
    key(&mut app, KeyCode::Esc);
    assert_eq!(app.editor.text(), "Recalled prompt");
    let caret = app.editor.cursor_offset();
    let revision = app.editor_revision;
    assert_eq!(app.history_pos, Some(("deep".into(), 0)));

    app.request_quit();
    key(&mut app, KeyCode::Char(' '));
    key(&mut app, KeyCode::Char('v'));
    assert!(app.quit_confirmation.is_some() && app.leader.is_none());
    assert!(!matches!(
        app.chat_work(),
        Some(Work::SetChatPresentation(_))
    ));
    key(&mut app, KeyCode::Esc);

    for (all, label) in [(true, "All"), (false, "Quiet")] {
        key(&mut app, KeyCode::Char(' '));
        key(&mut app, KeyCode::Char('v'));
        let Some(Work::SetChatPresentation(view)) = app.chat_work() else {
            panic!("expected view update from the Normal composer");
        };
        assert_eq!(view.id, "deep".into());
        assert_eq!(view.all_activity, all);
        app.chat_presentation_done(view, Ok(()));
        let contents = draw(&mut app, 80, 24);
        assert!(contents.lines().nth(1).unwrap().trim_end().ends_with(label));
        assert!(
            !contents.contains("Nested agent answer"),
            "the reply stays folded"
        );
        assert_eq!(app.transcript.view.focused, Some(0));
        assert_eq!(app.focus, Focus::Input);
        assert!(app.editor.accepts_global_shortcuts());
        assert_eq!(app.editor.text(), "Recalled prompt");
        assert_eq!(app.editor.cursor_offset(), caret);
        assert_eq!(app.editor_revision, revision);
        assert_eq!(app.history_pos, Some(("deep".into(), 0)));
    }
    key(&mut app, KeyCode::Char('i'));
    key(&mut app, KeyCode::Down);
    assert!(
        app.editor.text().is_empty(),
        "can continue browsing prompt history"
    );
}

#[test]
fn missing_source_is_labeled_literal_and_requires_an_explicit_fold() {
    let mut app = rich_app("lead");
    app.note_project_gap(&"lead".into());
    app.refresh_chat();
    let request = chat_request(&mut app);
    chat_baseline(
        &mut app,
        request,
        vec![reply(1, "fallback", None, "**indexed only**", true)],
        false,
    );
    let request = chat_request(&mut app);
    assert!(
        request
            .params
            .keys
            .iter()
            .any(|key| key.kind == ChatBlockKind::Settlement && key.id == "fallback")
    );
    chat_baseline(
        &mut app,
        request,
        vec![reply(1, "fallback", None, "**indexed only**", true)],
        false,
    );
    let contents = draw(&mut app, 80, 24);
    assert!(contents.contains("indexed excerpt (truncated)"));
    assert!(contents.contains("**indexed only**"));
    assert_no_chat_write(&mut app);
    select_latest(&mut app);
    let mark = explicit(&mut app);
    assert_eq!(mark.key.kind, ChatBlockKind::Settlement);
    assert_eq!(mark.lead_receipt, Some("fallback".into()));
}

#[test]
fn ambiguous_source_id_never_gets_a_write_or_duplicate_indexed_copy() {
    let mut app = rich_app("lead");
    with_entries(
        &mut app,
        vec![
            entry("message", "Identical answer"),
            entry("message", "Other part"),
        ],
    );
    app.refresh_chat();
    let request = chat_request(&mut app);
    assert!(request.params.keys.is_empty());
    chat_baseline(
        &mut app,
        request,
        vec![reply(
            1,
            "settlement",
            Some("message"),
            "Identical answer",
            false,
        )],
        false,
    );
    let contents = draw(&mut app, 80, 24);
    assert_eq!(contents.matches("Identical answer").count(), 1);
    assert!(contents.contains("Other part"));
    key(&mut app, KeyCode::Enter);
    assert!(!matches!(app.chat_work(), Some(Work::SetChatBlockSeen(_))));
}

#[test]
fn enter_without_a_state_baseline_only_reloads_and_never_replays() {
    let mut app = rich_app("deep");
    with_entries(&mut app, vec![entry("message", "Owned by deep")]);
    let request = chat_request(&mut app);
    app.chat_state_loaded(request, Err("temporary read failure".into()));
    select_latest(&mut app);
    key(&mut app, KeyCode::Enter);
    let request = chat_request(&mut app);
    chat_baseline(&mut app, request, vec![], false);
    draw(&mut app, 80, 24);
    assert!(
        app.chat_work().is_none(),
        "the earlier Enter must not replay"
    );
    assert!(explicit(&mut app).seen);
}

#[test]
fn unfinished_assistant_is_not_folded_before_its_exact_settlement_exists() {
    let mut app = rich_app("lead");
    let lead = app
        .agents
        .iter_mut()
        .find(|row| row.id == "lead".into())
        .unwrap();
    lead.status = demi_protocol::agent::RunStatus::Thinking;
    with_entries(&mut app, vec![entry("in-progress", "Growing answer")]);
    load_unseen(&mut app, vec![]);
    select_latest(&mut app);
    key(&mut app, KeyCode::Enter);
    assert!(app.chat_work().is_none());

    let lead = app
        .agents
        .iter_mut()
        .find(|row| row.id == "lead".into())
        .unwrap();
    lead.status = demi_protocol::agent::RunStatus::Idle;
    app.refresh_chat();
    load_unseen(
        &mut app,
        vec![reply(
            1,
            "settlement",
            Some("in-progress"),
            "Growing answer",
            false,
        )],
    );
    draw(&mut app, 80, 24);
    let mark = explicit(&mut app);
    assert_eq!(mark.lead_receipt, Some("settlement".into()));
}

#[test]
fn stale_refusal_refreshes_the_link_but_does_not_replay_the_fold_choice() {
    let mut app = rich_app("lead");
    app.editor.set_text("keep this draft");
    with_entries(&mut app, vec![entry("message", "Complete answer")]);
    load_unseen(
        &mut app,
        vec![reply(1, "old", Some("message"), "Complete answer", false)],
    );
    select_latest(&mut app);
    let old = explicit(&mut app);
    assert_eq!(old.lead_receipt, Some("old".into()));
    app.chat_seen_done(
        old,
        Err(OperationError::Refused("stale lead receipt".into())),
    );
    assert!(app.notice_text().contains("refused: stale lead receipt"));
    assert!(app.issue_origins().next().is_none());
    draw(&mut app, 80, 24);
    key(&mut app, KeyCode::Enter);
    assert!(
        app.notice_text()
            .contains("Checking whether this reply is collapsed")
    );
    let request = chat_request(&mut app);
    chat_baseline(
        &mut app,
        request,
        vec![reply(2, "new", Some("message"), "Complete answer", false)],
        false,
    );
    draw(&mut app, 80, 24);
    assert_no_chat_write(&mut app);
    assert_eq!(explicit(&mut app).lead_receipt, Some("new".into()));
    assert_eq!(app.editor.text(), "keep this draft");
}

#[test]
fn a_dead_command_worker_retires_a_queued_chat_view_change() {
    let mut app = rich_app("lead");
    app.editor.set_text("keep this draft");
    app.link.reported_presence = Some(app.presence());
    app.commands_due = true;
    let (commands, rx) = mpsc::sync_channel(1);
    let (tx, replies) = mpsc::sync_channel(1);
    let worker = Worker::command_channels(commands, replies);
    app.pump(&worker);
    assert!(matches!(rx.try_recv(), Ok(Work::Commands(id)) if id == "lead".into()));
    draw(&mut app, 80, 24);
    key(&mut app, KeyCode::Char(' '));
    key(&mut app, KeyCode::Char('v'));
    assert!(app.chat_layout_write_pending());
    drop(tx);
    drop(rx);
    app.pump(&worker);
    assert!(!app.chat_layout_write_pending());
    assert!(
        app.notice_text()
            .contains("Chat view update for lead not attempted")
    );
    assert!(!app.chat_all_activity());
    assert_eq!(app.editor.text(), "keep this draft");
    assert!(app.issue_origins().next().is_none());

    key(&mut app, KeyCode::Char(' '));

    key(&mut app, KeyCode::Char('v'));
    assert!(!app.chat_layout_write_pending());
}

#[test]
fn chat_mailbox_rejection_is_not_attempted_for_either_write() {
    for full in [false, true] {
        for operation in ["fold state", "chat view"] {
            let mut app = rich_app("lead");
            app.editor.set_text("keep this draft");
            with_entries(&mut app, vec![entry("message", "Complete answer")]);
            load_unseen(
                &mut app,
                vec![reply(
                    1,
                    "answer",
                    Some("message"),
                    "Complete answer",
                    false,
                )],
            );
            app.link.reported_presence = Some(app.presence());
            app.commands_due = false;
            draw(&mut app, 80, 24);
            match operation {
                "fold state" => {
                    select_latest(&mut app);
                    key(&mut app, KeyCode::Enter);
                }
                "chat view" => {
                    key(&mut app, KeyCode::Char(' '));
                    key(&mut app, KeyCode::Char('v'));
                }
                _ => unreachable!(),
            }
            let (commands, receiver) = mpsc::sync_channel(1);
            let _receiver = if full {
                commands.send(Work::Snapshot).unwrap();
                Some(receiver)
            } else {
                drop(receiver);
                None
            };
            let (_replies_tx, replies) = mpsc::sync_channel(1);
            app.pump(&Worker::command_channels(commands, replies));
            let notice = app.notice_text().to_lowercase();
            assert!(
                notice.contains(&format!("{operation} update for lead not attempted")),
                "{notice}"
            );
            assert!(app.issue_origins().next().is_none());
            assert!(!app.chat_layout_write_pending());
            assert!(!app.chat_all_activity());
            assert_eq!(app.editor.text(), "keep this draft");
            draw(&mut app, 80, 24);
            assert!(!matches!(
                app.chat_work(),
                Some(Work::SetChatBlockSeen(_) | Work::SetChatPresentation(_))
            ));
        }
    }
}

#[test]
fn modal_or_lost_focus_wins_and_uncertain_explicit_write_is_not_retried() {
    let mut app = rich_app("lead");
    with_entries(&mut app, vec![entry("message", "Complete answer")]);
    load_unseen(
        &mut app,
        vec![reply(
            1,
            "settlement",
            Some("message"),
            "Complete answer",
            false,
        )],
    );
    select_latest(&mut app);
    app.project_terminal_focus(false);
    key(&mut app, KeyCode::Enter);
    assert!(app.chat_work().is_none());
    app.project_terminal_focus(true);
    draw(&mut app, 80, 24);
    key(&mut app, KeyCode::Char('?'));
    draw(&mut app, 80, 24);
    key(&mut app, KeyCode::Enter);
    assert!(!matches!(app.chat_work(), Some(Work::SetChatBlockSeen(_))));
    app.help = false;
    draw(&mut app, 80, 24);
    let params = explicit(&mut app);
    app.chat_seen_done(
        params,
        Err(OperationError::Unconfirmed("lost acknowledgment".into())),
    );
    assert_eq!(
        app.issue_origins().next(),
        Some(&RecoveryOrigin::Mutation("fold state", "lead".into()))
    );
    let request = chat_request(&mut app);
    chat_baseline(
        &mut app,
        request,
        vec![reply(
            1,
            "settlement",
            Some("message"),
            "Complete answer",
            false,
        )],
        false,
    );
    draw(&mut app, 80, 24);
    assert!(app.chat_work().is_none());
}
