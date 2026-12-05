use super::*;
use crate::app::host::Snapshot;
use crossterm::event::KeyModifiers;
use demi_protocol::acp::{ContentChunk, MessageId, TextContent};
use demi_protocol::agent::{AgentRow, RunStatus};
use demi_protocol::daemon::Notification;
use demi_protocol::event::TranscriptEntry;
use demi_protocol::ids::Timestamp;
use demi_protocol::transcript::Transcript;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use serde_json::json;

fn row(id: &str, parent: Option<&str>) -> AgentRow {
    serde_json::from_value(json!({
        "id": id, "name": id, "role": if parent.is_none() { "director" } else { "worker" },
        "parentId": parent, "depth": if id == "deep" { 2 } else { usize::from(parent.is_some()) },
        "harness": "pi", "cwd": "/tmp", "lifecycle": {"state":"running"},
        "status": "idle", "openRequests": 0
    }))
    .unwrap()
}

fn reply(id: &str, source: Option<&str>, text: &str, truncated: bool) -> LeadReply {
    serde_json::from_value(json!({
        "id": id, "result": {"id":"lead", "name":"lead", "turn":1, "status":"done",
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
    app.reconcile_project_attention();
    assert!(
        matches!(app.project_work(), Some(Work::NewLeadReplies(root)) if root == "root".into())
    );
    app
}

fn load_replies(app: &mut App, replies: Vec<LeadReply>) {
    app.project_new_loaded("root".into(), Ok(vec!["lead".into()]));
    let Some(Work::LeadReplies(params)) = app.project_work() else {
        panic!("expected unseen page")
    };
    app.project_page_loaded(
        params,
        Ok(LeadReplyPage {
            replies,
            older_before: None,
        }),
    );
}

fn with_entries(app: &mut App, entries: Vec<TranscriptEntry>) {
    app.transcript.model = Transcript::from_entries(entries);
    app.transcript.view.sync(app.transcript.model.entries());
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

fn receipt(app: &mut App) -> SeeLeadRepliesParams {
    let Some(Work::SeeLeadReplies(params)) = app.project_work() else {
        panic!("expected exact seen work")
    };
    assert_eq!(params.root_id, "root".into());
    assert_eq!(params.lead_id, "lead".into());
    params
}

#[test]
fn header_and_chooser_show_grouped_new_only_on_project_leads() {
    let mut app = rich_app("root");
    assert!(!draw(&mut app, 80, 24).contains("New"));
    app.project_new_loaded(
        "root".into(),
        Ok(vec!["lead".into(), "deep".into(), "root".into()]),
    );
    let view = draw(&mut app, 80, 24);
    assert!(view.contains("New · General"));
    assert!(!view.contains(READ_HINT));
    key(&mut app, KeyCode::Char(' '));
    key(&mut app, KeyCode::Char('w'));
    let view = draw(&mut app, 80, 24);
    assert!(view.lines().any(|line| line.contains("lead New")), "{view}");
    assert!(!view.contains("General New"));
    assert!(!view.contains("deep New"));
    assert_eq!(app.selected, Some("root".into()));
    assert!(matches!(app.project_work(), Some(Work::NewLeadReplies(_))));
}

#[test]
fn project_pill_shows_new_only_for_the_selected_subtree_or_own_general() {
    let mut app = rich_app("root");
    let mut deeper = row("deeper", Some("deep"));
    deeper.depth = 3;
    let mut other_deep = row("other-deep", Some("other"));
    other_deep.depth = 2;
    app.agents.extend([
        deeper,
        row("other", Some("root")),
        other_deep,
        row("peer", None),
        row("peer-lead", Some("peer")),
        row("orphan", Some("missing")),
    ]);
    app.project_new_loaded("root".into(), Ok(vec!["lead".into()]));

    let assert_pill = |app: &mut App, selected: &str, label: &str, new: bool| {
        app.selected = Some(selected.into());
        app.sync_editor_agent();
        app.reconcile_project_attention();
        for width in [80, 10] {
            let view = draw(app, width, 24);
            let header = view.lines().next().unwrap();
            let pill = match (width, new) {
                (10, true) => "*▾".into(),
                (10, false) => "P▾".into(),
                (_, true) => format!(" New · {label} ▾ "),
                (_, false) => format!(" {label} ▾ "),
            };
            assert!(header.contains(&pill), "{selected} at {width}: {header}");
            assert_eq!(
                header.contains("New") || header.contains('*'),
                new,
                "{selected} at {width}: {header}"
            );
        }
    };

    for (selected, label, new) in [
        ("lead", "lead", true),
        ("deeper", "lead", true),
        ("other", "other", false),
        ("other-deep", "other", false),
        ("root", "General", true),
        ("peer", "General", false),
        ("peer-lead", "peer-lead", false),
        ("orphan", "Projects", false),
    ] {
        assert_pill(&mut app, selected, label, new);
    }

    // The original project cleared, but the sibling still keeps General New.
    app.project_new_loaded("root".into(), Ok(vec!["other".into()]));
    assert_pill(&mut app, "deeper", "lead", false);
    assert_pill(&mut app, "other-deep", "other", true);
    assert_pill(&mut app, "root", "General", true);

    // Clearing this director's last unread project removes its General New
    // even when another director still has an unread lead.
    app.project_new_loaded("peer".into(), Ok(vec!["peer-lead".into()]));
    app.project_new_loaded("root".into(), Ok(Vec::new()));
    assert_pill(&mut app, "other", "other", false);
    assert_pill(&mut app, "root", "General", false);
    assert_pill(&mut app, "peer", "General", true);
    assert_pill(&mut app, "orphan", "Projects", false);
}

#[test]
fn matching_nontruncated_reply_clears_only_with_a_painted_live_tail() {
    let mut app = rich_app("lead");
    with_entries(&mut app, vec![entry("message", "Complete answer")]);
    load_replies(
        &mut app,
        vec![reply(
            "settlement",
            Some("message"),
            "Complete answer",
            false,
        )],
    );
    assert!(app.project_work().is_none(), "hydration is not a receipt");
    app.focus = Focus::Input;
    draw(&mut app, 80, 24);
    assert!(app.project_work().is_none(), "the composer is focused");
    app.focus = Focus::Transcript;
    key(&mut app, KeyCode::Char(' '));
    key(&mut app, KeyCode::Char('w'));
    draw(&mut app, 80, 24);
    assert!(
        !matches!(app.project_work(), Some(Work::SeeLeadReplies(_))),
        "chooser occludes tail"
    );
    key(&mut app, KeyCode::Esc);
    draw(&mut app, 80, 24);
    let marked = receipt(&mut app);
    assert_eq!(marked.ids, ["settlement".into()]);
    app.project_receipt_done(marked, Ok(()));
    assert!(
        app.lead_has_new(&"root".into(), &"lead".into()),
        "badge reconciles with fresh read, not a guess"
    );
    assert!(matches!(app.project_work(), Some(Work::NewLeadReplies(_))));
    app.project_new_loaded("root".into(), Ok(vec![]));
    assert!(!app.lead_has_new(&"root".into(), &"lead".into()));
}

#[test]
fn soft_wrapped_prose_can_be_shown_in_full() {
    let body = "This whole result is visible as plain wrapped prose in the lead conversation.";
    let mut app = rich_app("lead");
    with_entries(&mut app, vec![entry("message", body)]);
    load_replies(
        &mut app,
        vec![reply("settlement", Some("message"), body, false)],
    );
    draw(&mut app, 35, 24);
    assert!(app.transcript.view.visible(24).len() > 1);
    assert_eq!(receipt(&mut app).ids, ["settlement".into()]);
}

#[test]
fn scrollback_focus_and_resize_revoke_a_previously_painted_receipt() {
    let mut app = rich_app("lead");
    let mut entries = (0..90)
        .map(|i| entry(&format!("old-{i}"), "Past conversation"))
        .collect::<Vec<_>>();
    entries.push(entry("message", "Complete answer"));
    with_entries(&mut app, entries);
    load_replies(
        &mut app,
        vec![reply(
            "settlement",
            Some("message"),
            "Complete answer",
            false,
        )],
    );
    draw(&mut app, 80, 24);
    key(&mut app, KeyCode::Up);
    assert!(!draw(&mut app, 80, 24).contains(READ_HINT));
    assert!(app.project_work().is_none());
    key(&mut app, KeyCode::Down);
    draw(&mut app, 80, 24);
    app.focus = Focus::Inbox;
    assert!(
        app.project_work().is_none(),
        "a known overlay wins without requiring another draw"
    );
    app.focus = Focus::Transcript;
    draw(&mut app, 80, 24);
    app.terminal_resized();
    assert!(app.project_work().is_none());
    draw(&mut app, 80, 24);
    app.project_terminal_focus(false);
    draw(&mut app, 80, 24);
    assert!(app.project_work().is_none());
    app.project_terminal_focus(true);
    draw(&mut app, 80, 24);
    app.begin_terminal_handoff(None);
    assert!(app.project_work().is_none());
    app.finish_terminal_handoff();
    draw(&mut app, 80, 24);
    assert_eq!(receipt(&mut app).ids, ["settlement".into()]);
}

#[test]
fn failed_proofs_use_the_typed_reader_and_exact_per_item_mark() {
    let long = (0..90)
        .map(|i| format!("answer row {i}"))
        .collect::<Vec<_>>()
        .join("\n\n");
    for (body, source, transcript_body, truncated) in [
        ("same text", Some("different-id"), "same text", false),
        ("settled text", Some("message"), "streamed text", false),
        ("same text", None, "same text", false),
        ("same text", Some("message"), "same text", true),
        (
            "[reference](https://example.org)",
            Some("message"),
            "[reference](https://example.org)",
            false,
        ),
        // These preserve all non-space characters, but not the original
        // visible whitespace. Requiring exact logical copy text rejects them.
        ("\n\nSame prose", Some("message"), "\n\nSame prose", false),
        ("    indented", Some("message"), "    indented", false),
        ("a\tb", Some("message"), "a\tb", false),
        (long.as_str(), Some("message"), long.as_str(), false),
    ] {
        let mut app = rich_app("lead");
        with_entries(&mut app, vec![entry("message", transcript_body)]);
        load_replies(
            &mut app,
            vec![
                reply("first", source, body, truncated),
                reply("another", None, "Another result", false),
            ],
        );
        assert!(draw(&mut app, 80, 24).contains(READ_HINT));
        assert!(
            app.project_work().is_none(),
            "should not mark {source:?} / truncated={truncated}"
        );
        key(&mut app, KeyCode::Char('r'));
        key(&mut app, KeyCode::Char('m'));
        assert!(
            app.project_work().is_none(),
            "unpainted card cannot be marked"
        );
        let view = draw(&mut app, 80, 24);
        assert!(view.contains("New project reply"));
        assert!(view.contains("lead · turn 1"));
        if truncated {
            assert!(view.contains("Result text truncated"));
            assert!(view.contains("m acknowledge excerpt"));
            assert!(!view.contains("m mark seen"));
        } else {
            assert!(view.contains("m mark seen"));
        }
        key(&mut app, KeyCode::Char('p'));
        assert!(
            !app.chat_header.is_open(),
            "reader owns project navigation keys"
        );
        draw(&mut app, 80, 24);
        key(&mut app, KeyCode::Char('m'));
        let exact = receipt(&mut app);
        assert_eq!(exact.ids, ["first".into()]);
        app.project_receipt_done(exact, Ok(()));
        assert!(draw(&mut app, 80, 24).contains("Another result"));
        assert_eq!(app.selected, Some("lead".into()));
        assert_eq!(app.focus, Focus::Transcript);
    }
}

#[test]
fn gaps_and_failed_reads_retain_proven_new() {
    let mut app = rich_app("lead");
    load_replies(&mut app, vec![reply("settlement", None, "Typed", false)]);
    app.note_project_gap(&"lead".into());
    assert!(draw(&mut app, 80, 24).contains(PROJECT_HISTORY_GAP));
    assert!(app.lead_has_new(&"root".into(), &"lead".into()));
    assert!(app.project_work().is_none());
    app.notify(Notification::Row(row("lead", Some("root"))));
    assert!(matches!(app.project_work(), Some(Work::NewLeadReplies(_))));
    app.project_new_loaded("root".into(), Err("dropped connection".into()));
    assert!(app.lead_has_new(&"root".into(), &"lead".into()));
    assert!(draw(&mut app, 80, 24).contains(PROJECT_HISTORY_GAP));
}

#[test]
fn compact_pill_retains_separate_gap_and_new_badges() {
    let mut app = rich_app("lead");
    load_replies(
        &mut app,
        vec![reply("old", None, "An excerpt of the old result", true)],
    );
    app.note_project_gap(&"lead".into());
    let view = draw(&mut app, 28, 24);
    let header = view.lines().next().unwrap();
    assert!(header.contains("! New"), "{header}");
    key(&mut app, KeyCode::Char(' '));
    key(&mut app, KeyCode::Char('w'));
    assert!(
        draw(&mut app, 80, 24)
            .lines()
            .any(|row| row.contains("lead New · History incomplete"))
    );
    key(&mut app, KeyCode::Esc);
    draw(&mut app, 28, 24);
    key(&mut app, KeyCode::Char('r'));
    let view = draw(&mut app, 28, 24);
    assert!(view.contains("History incomplete"));
    assert!(view.contains("m acknowledge excerpt"));
    key(&mut app, KeyCode::Char('m'));
    assert_eq!(receipt(&mut app).ids, ["old".into()]);
}

#[test]
fn previous_at_older_page_boundary_can_reload_the_newest_page() {
    use demi_protocol::project::MAX_LEAD_REPLY_BATCH;

    let mut app = rich_app("lead");
    let replies = (1..=MAX_LEAD_REPLY_BATCH)
        .map(|i| {
            reply(
                &format!("reply-{i}"),
                None,
                &format!("Result number {i}."),
                false,
            )
        })
        .collect();
    app.project_new_loaded("root".into(), Ok(vec!["lead".into()]));
    let Some(Work::LeadReplies(newest)) = app.project_work() else {
        panic!("expected initial page")
    };
    let end_id = DeliveryId(format!("reply-{MAX_LEAD_REPLY_BATCH}"));
    let first_page = LeadReplyPage {
        replies,
        older_before: Some(end_id.clone()),
    };
    app.project_page_loaded(newest, Ok(first_page.clone()));
    draw(&mut app, 80, 24);
    key(&mut app, KeyCode::Char('r'));
    for _ in 0..MAX_LEAD_REPLY_BATCH {
        key(&mut app, KeyCode::Char('n'));
    }
    let Some(Work::LeadReplies(older)) = app.project_work() else {
        panic!("expected older page")
    };
    assert_eq!(older.before, Some(end_id));
    app.project_page_loaded(
        older,
        Ok(LeadReplyPage {
            replies: vec![reply("older", None, "An older result.", false)],
            older_before: None,
        }),
    );
    let view = draw(&mut app, 80, 24);
    assert!(view.contains("Older page · p newest"));
    assert!(view.contains("An older result."));
    key(&mut app, KeyCode::Char('p'));
    let Some(Work::LeadReplies(newest)) = app.project_work() else {
        panic!("expected newest page")
    };
    assert_eq!(newest.before, None);
    app.project_page_loaded(newest, Ok(first_page));
    assert!(draw(&mut app, 80, 24).contains("Result number 1."));
    assert!(app.project_work().is_none());
}

#[test]
fn notice_strip_leaves_the_fully_visible_reply_eligible_for_a_receipt() {
    let mut app = rich_app("lead");
    with_entries(&mut app, vec![entry("message", "Complete answer")]);
    load_replies(
        &mut app,
        vec![reply(
            "settlement",
            Some("message"),
            "Complete answer",
            false,
        )],
    );
    app.notice(Severity::Info, "A wide notification".repeat(8));
    draw(&mut app, 80, 24);
    let notice = app.message.preview();
    assert!(!notice.is_empty());
    assert!(notice.bottom() <= app.hit_rects.transcript_inner.y);
    assert_eq!(receipt(&mut app).ids, ["settlement".into()]);
}

#[test]
fn directors_picker_discovers_new_in_another_root_without_switching() {
    let mut app = rich_app("root");
    app.agents
        .extend([row("peer", None), row("peer-lead", Some("peer"))]);
    assert!(
        app.project_work().is_none(),
        "other roots are not polled on sight"
    );
    draw(&mut app, 80, 24);
    key(&mut app, KeyCode::Char(' '));
    key(&mut app, KeyCode::Char('g'));
    assert!(
        matches!(app.project_work(), Some(Work::NewLeadReplies(root)) if root == "peer".into())
    );
    app.project_new_loaded("peer".into(), Ok(vec!["peer-lead".into()]));
    assert!(
        matches!(app.project_work(), Some(Work::NewLeadReplies(root)) if root == "root".into())
    );
    app.project_new_loaded("root".into(), Ok(Vec::new()));
    assert!(
        draw(&mut app, 80, 24)
            .lines()
            .any(|line| line.contains("peer") && line.contains(" New"))
    );
    assert_eq!(app.selected, Some("root".into()));
    assert!(app.project_work().is_none());
}

#[test]
fn identical_running_row_from_second_owner_refreshes_without_replacing_open_card() {
    let mut app = rich_app("lead");
    app.agents[1].status = RunStatus::Thinking;
    let running_lead = app.agents[1].clone();
    load_replies(
        &mut app,
        vec![reply("settlement", None, "Typed result", false)],
    );
    draw(&mut app, 80, 24);
    key(&mut app, KeyCode::Char('r'));
    assert!(draw(&mut app, 80, 24).contains("m mark seen"));
    app.notify(Notification::Row(running_lead));
    assert!(matches!(app.project_work(), Some(Work::NewLeadReplies(_))));
    app.project_new_loaded("root".into(), Ok(Vec::new()));
    let view = draw(&mut app, 80, 24);
    assert!(view.contains("Typed result"));
    assert!(view.contains("No unseen replies"));
    key(&mut app, KeyCode::Char('m'));
    assert!(app.project_work().is_none());
}

#[test]
fn receipts_are_not_automatically_retried_after_uncertain_outcome() {
    let mut app = rich_app("lead");
    with_entries(&mut app, vec![entry("message", "Complete answer")]);
    let reply = reply("settlement", Some("message"), "Complete answer", false);
    load_replies(&mut app, vec![reply.clone()]);
    draw(&mut app, 80, 24);
    let marked = receipt(&mut app);
    app.project_receipt_done(marked, Err("lost response".into()));
    assert!(matches!(app.project_work(), Some(Work::NewLeadReplies(_))));
    load_replies(&mut app, vec![reply]);
    draw(&mut app, 80, 24);
    assert!(app.project_work().is_none());
    key(&mut app, KeyCode::Char('r'));
    draw(&mut app, 80, 24);
    key(&mut app, KeyCode::Char('m'));
    assert_eq!(receipt(&mut app).ids, ["settlement".into()]);
}
