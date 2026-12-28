use super::*;
use crate::app::inbox::LEGACY_REVIEW_QUIET;

#[path = "handoff_tests.rs"]
mod handoff;
use demi_protocol::interaction::CloseOutcome;
use demi_render::theme;
use ratatui::buffer::{Buffer, Cell};
use ratatui::style::Modifier;

const INBOX_SIZES: [(u16, u16); 5] = [(40, 22), (40, 40), (54, 28), (80, 24), (120, 24)];

fn paint(app: &mut App, width: u16, height: u16) -> Buffer {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| app.draw(frame)).unwrap();
    terminal.backend().buffer().clone()
}

fn row_index(buffer: &Buffer, needle: &str) -> u16 {
    (0..buffer.area.height)
        .find(|&y| row_text(buffer, y).contains(needle))
        .unwrap_or_else(|| {
            panic!(
                "missing row {needle:?}:\n{}",
                buffer_rows(buffer).join("\n")
            )
        })
}

fn cell_at_text<'a>(buffer: &'a Buffer, needle: &str) -> &'a Cell {
    for y in 0..buffer.area.height {
        if let Some(byte) = row_text(buffer, y).find(needle) {
            let mut bytes = 0;
            for x in 0..buffer.area.width {
                let cell = &buffer[(x, y)];
                if bytes == byte {
                    return cell;
                }
                bytes += cell.symbol().len();
            }
        }
    }
    panic!("missing {needle:?}:\n{}", buffer_rows(buffer).join("\n"));
}

fn enter() -> KeyEvent {
    code(CrosstermKeyCode::Enter)
}

fn alt_arrow(key: CrosstermKeyCode) -> KeyEvent {
    KeyEvent::new(key, KeyModifiers::ALT)
}

fn permission(options: Value) -> InteractionRequest {
    serde_json::from_value(json!({
        "id":"permission", "agentId":"agent-b", "createdAt":1, "nativeId":"native-permission",
        "body":{"kind":"permission","request":{
            "sessionId":"s", "toolCall":{"toolCallId":"t", "title":"Write the preview",
                "locations":[{"path":"/docs/staging/report.md"}], "rawInput":{"mode":"write"}},
            "options":options
        }}
    }))
    .unwrap()
}

fn answer(app: &mut App, request_id: &str) -> (Value, u64) {
    let Some(Work::Respond {
        id,
        response,
        revision,
        ..
    }) = app.pending.take()
    else {
        panic!("Expected an answer addressed to {request_id}");
    };
    assert_eq!(id, request_id.into());
    (
        serde_json::to_value(response).unwrap()["response"].clone(),
        revision,
    )
}

#[test]
fn permission_shows_actual_scope_and_denial_is_a_decision_not_a_decline() {
    for (width, height) in INBOX_SIZES {
        let mut app = app();
        app.inbox.requests = vec![permission(json!([
            {"optionId":"grant", "name":"Allow once", "kind":"allow_once"},
            {"optionId":"deny", "name":"Deny", "kind":"reject_once"}
        ]))];
        assert!(app.open_request_by_id(&"permission".into()));
        let rendered = screen(&mut app, width, height);
        for text in ["Write the preview", "Path: /docs/staging/report.md", "Deny"] {
            assert!(
                rendered.contains(text),
                "{width}x{height}, missing {text}: {rendered}"
            );
        }
        app.key(key('y'));
        app.key(key('n'));
        app.key(repeat(CrosstermKeyCode::Enter));
        assert!(app.pending.is_none());
        app.key(enter());
        let (result, revision) = answer(&mut app, "permission");
        assert_eq!(
            result,
            json!({"outcome":{"outcome":"selected","optionId":"deny"}})
        );
        app.complete(Completion::Responded {
            agent: "agent-b".into(),
            id: "permission".into(),
            revision,
            result: Ok(()),
        });
        assert!(screen(&mut app, width, height).contains("Permission denied"));
        app.key(enter());
        assert!(app.pending.is_none());
    }
}

#[test]
fn phone_permission_scope_wraps_and_scrolls_to_the_exact_path_suffix() {
    for (width, height) in [(40, 22), (54, 28)] {
        let mut app = app();
        let mut request = serde_json::to_value(permission(json!([
            {"optionId":"grant", "name":"Allow once", "kind":"allow_once"}
        ])))
        .unwrap();
        request["body"]["request"]["toolCall"]["locations"][0]["path"] = json!(format!(
            "/docs/{}/exact.md",
            "a-long-directory-name/".repeat(30)
        ));
        app.inbox.requests = vec![serde_json::from_value(request).unwrap()];
        assert!(app.open_request_by_id(&"permission".into()));
        let initial = screen(&mut app, width, height);
        assert!(
            initial.contains("Path: /docs/") && !initial.contains("exact.md"),
            "{initial}"
        );
        for _ in 0..12 {
            app.key(code(CrosstermKeyCode::PageDown));
            screen(&mut app, width, height);
        }
        let last = screen(&mut app, width, height);
        // The suffix itself may land across the last two viewport rows.
        let rejoined = last.lines().map(str::trim_end).collect::<String>();
        assert!(
            rejoined.contains("/exact.md") && last.contains("Allow once"),
            "{last}"
        );
        assert!(
            app.pending.is_none(),
            "scrolling must not grant the permission"
        );
    }
}

#[test]
fn grant_only_permission_never_defaults_to_a_grant() {
    let mut app = app();
    app.inbox.requests = vec![permission(json!([
        {"optionId":"grant", "name":"Always", "kind":"allow_always"}
    ]))];
    app.open_request_by_id(&"permission".into());
    app.key(enter());
    assert!(app.pending.is_none());
    let rendered = screen(&mut app, 54, 28);
    assert!(rendered.contains("Allow and remember"), "{rendered}");
    app.key(ctrl('x'));
    assert_eq!(
        answer(&mut app, "permission").0,
        json!({"outcome":{"outcome":"cancelled"}})
    );
}

#[test]
fn actual_acp_array_owns_space_and_keeps_checked_ids_across_form_switch_and_resize() {
    let mut app = app();
    app.inbox.requests = vec![
        request(
            "array",
            "agent-a",
            json!({
                "type":"array", "items":{"anyOf":[
                    {"const":"mac-id", "title":"macOS"},
                    {"const":"docs-id", "title":"Docs only"},
                    {"const":"linux-id", "title":"Linux"}
                ]}, "minItems":2, "maxItems":2, "default":["linux-id"]
            }),
        ),
        text_request("text", "agent-b"),
    ];
    app.open_request_by_id(&"array".into());
    assert!(screen(&mut app, 54, 28).contains("[x] Linux"));
    app.key(enter());
    assert!(app.pending.is_none(), "minimum enforced");
    app.key(key(' '));
    assert!(
        app.leader.is_none(),
        "Space belongs to this array, not leader"
    );
    app.key(code(CrosstermKeyCode::Down));
    app.key(key(' '));
    app.key(enter());
    assert!(app.pending.is_none(), "maximum enforced");
    app.key(key(' '));
    app.key(key(']'));
    app.paste(" separate");
    app.key(alt_arrow(CrosstermKeyCode::Left));
    let rendered = screen(&mut app, 40, 22);
    for text in ["[x] macOS", "[x] Linux", "[ ] Docs only"] {
        assert!(rendered.contains(text), "{rendered}");
    }
    app.key(enter());
    assert_eq!(
        answer(&mut app, "array").0,
        json!({"action":"accept","content":{"answer":["mac-id","linux-id"]}})
    );
}

#[test]
fn exact_route_and_expiry_keep_form_and_composer_drafts_separate() {
    let mut app = app();
    app.editor.set_text("held chat draft");
    let chat_target = app.selected.clone();
    app.inbox.requests = vec![text_request("A", "agent-a"), text_request("B", "agent-b")];
    assert!(app.open_request_by_id(&"B".into()));
    app.key(key(' '));
    type_text(&mut app, "draft B");
    app.key(alt_arrow(CrosstermKeyCode::Left));
    app.paste(" unique A");
    app.key(alt_arrow(CrosstermKeyCode::Right));
    assert_eq!(app.inbox.editor.text(), "default-B draft B");
    assert_eq!(app.selected, chat_target);
    app.close_inbox_request(&"agent-b".into(), &"B".into(), CloseOutcome::Expired);
    let view = screen(&mut app, 54, 28);
    for text in ["Request expired", "default-B draft B"] {
        assert!(view.contains(text), "{view}");
    }
    assert!(
        !view.contains("Draft held") && !view.contains("held chat draft"),
        "{view}"
    );
    assert!(!app.open_request_by_id(&"B".into()));
    assert!(
        app.interrupt_target().is_none(),
        "receipt must not retarget interrupt either"
    );
    app.paste("oops");
    app.key(enter());
    assert!(app.pending.is_none());
    app.key(code(CrosstermKeyCode::Esc));
    app.key(enter());
    assert_eq!(app.inbox.editor.text(), "default-A unique A");
    assert_eq!(app.editor.text(), "held chat draft");
}

#[test]
fn phone_layout_keeps_request_address_when_prompt_scrolls_with_a_wide_name() {
    let mut app = app();
    let long = "Unbounded 🧑🏽‍💻 agent name ".repeat(5);
    app.agents.push(tree_agent("agent-b", &long, None));
    let mut request = text_request("q-pinned", "agent-b");
    let prompt = (0..40)
        .map(|n| format!("Prompt row {n:02}"))
        .collect::<Vec<_>>()
        .join("\n");
    request = with_message(request, &prompt);
    app.inbox.requests = vec![request];
    assert!(app.open_request_by_id(&"q-pinned".into()));
    let initial = screen(&mut app, 40, 22);
    assert!(initial.contains("q-pinned · Text") && initial.contains("Prompt row 00"));
    app.key(code(CrosstermKeyCode::PageDown));
    let scrolled = screen(&mut app, 40, 22);
    assert!(scrolled.contains("q-pinned · Text") && !scrolled.contains("Prompt row 00"));
    assert!(scrolled.contains("default-q-pinned"));
}

#[test]
fn authored_question_and_descriptions_are_rich_but_choice_labels_stay_literal() {
    for (width, height) in INBOX_SIZES {
        let mut app = app();
        let choice_value = "native-**value**";
        let request = with_message(
            request(
                "rich",
                "agent-b",
                json!({
                    "type":"string", "description":"*Form hint* &#x202e;",
                    "oneOf":[{"const":choice_value,"title":"**LTS**","description":"Use `legacy`."}]
                }),
            ),
            "**Pick** a `runtime`.",
        );
        app.inbox.requests = vec![request];
        app.open_inbox();
        let list = paint(&mut app, width, height);
        assert!(
            cell_at_text(&list, "Pick")
                .modifier
                .contains(Modifier::BOLD)
        );
        assert!(!buffer_rows(&list).join("\n").contains("**Pick**"));
        app.key(enter());
        let detail = paint(&mut app, width, height);
        assert_eq!(cell_at_text(&detail, "runtime").fg, theme::ACCENT_COLOR);
        assert!(
            cell_at_text(&detail, "Form hint")
                .modifier
                .contains(Modifier::ITALIC)
        );
        assert_eq!(cell_at_text(&detail, "legacy").fg, theme::ACCENT_COLOR);
        cell_at_text(&detail, "**LTS**");
        cell_at_text(&detail, "\\u{202e}");
        assert!(!buffer_rows(&detail).join("\n").contains('\u{202e}'));
        app.key(repeat(CrosstermKeyCode::Enter));
        assert!(app.pending.is_none());
        app.key(KeyEvent::new_with_kind(
            CrosstermKeyCode::Enter,
            KeyModifiers::NONE,
            KeyEventKind::Release,
        ));
        app.key(enter());
        assert_eq!(
            answer(&mut app, "rich").0,
            json!({"action":"accept","content":{"answer":choice_value}})
        );
    }
}

#[test]
fn permission_evidence_and_receipt_text_are_styled_as_literal_data() {
    for (width, height) in INBOX_SIZES {
        let mut app = app();
        let mut wire = serde_json::to_value(permission(json!([
            {"optionId":"g", "name":"**Grant**", "kind":"allow_always"},
            {"optionId":"d", "name":"Deny once", "kind":"reject_once"}
        ])))
        .unwrap();
        let fields = &mut wire["body"]["request"]["toolCall"];
        fields["title"] = json!("`write` \u{001b}");
        fields["locations"] = json!([{"path":"/docs/**x**\nInput: other"}]);
        app.inbox.requests = vec![serde_json::from_value(wire).unwrap()];
        assert!(app.open_request_by_id(&"permission".into()));
        let detail = paint(&mut app, width, height);
        assert_eq!(
            cell_at_text(&detail, "`write`").fg,
            theme::ATTENTION.fg.unwrap()
        );
        assert_eq!(cell_at_text(&detail, "Path:").fg, theme::ACCENT_COLOR);
        cell_at_text(&detail, "/docs/**x**\\u{000a}");
        cell_at_text(&detail, "\\u{001b}");
        cell_at_text(&detail, "**Grant**");
        cell_at_text(&detail, "Allow and remember");
        app.key(enter());
        assert_eq!(
            answer(&mut app, "permission").0,
            json!({"outcome":{"outcome":"selected","optionId":"d"}})
        );
    }
    let mut app = app();
    app.inbox.requests = vec![request("closed", "agent-b", json!({"type":"string"}))];
    app.open_request_by_id(&"closed".into());
    let literal_answer = "**answer**\n`literal`";
    app.paste(literal_answer);
    app.close_inbox_request(&"agent-b".into(), &"closed".into(), CloseOutcome::Expired);
    let receipt = paint(&mut app, 40, 22);
    assert_eq!(
        cell_at_text(&receipt, "Request expired").fg,
        theme::ATTENTION.fg.unwrap()
    );
    cell_at_text(&receipt, "**answer**");
    cell_at_text(&receipt, "`literal`");
    let clipboard = ArtifactClipboard::default();
    app.clipboard = Some(Box::new(clipboard.clone()));
    app.key(key('y'));
    assert_eq!(&*clipboard.0.borrow(), &[literal_answer]);
}

#[test]
fn browsing_markdown_choice_rows_does_not_move_or_submit_the_selection() {
    let mut app = app();
    let description = (0..20)
        .map(|i| format!("- More about **choice A** ({i:02})\n"))
        .collect::<String>();
    app.inbox.requests = vec![request(
        "choices",
        "agent-a",
        json!({"type":"string","oneOf":[
            {"const":"A","title":"Choice A","description":description},
            {"const":"B","title":"Choice B"}
        ]}),
    )];
    app.open_request_by_id(&"choices".into());
    let initial = screen(&mut app, 54, 28);
    assert!(initial.contains("› 1. Choice A"));
    let choices = app.hit_rects.inbox_choices;
    app.mouse(MouseEventKind::ScrollDown, choices.x, choices.y);
    let browsed = screen(&mut app, 54, 28);
    assert!(browsed.contains("Enter reveal") && !browsed.contains("› 1. Choice A"));
    assert_eq!(app.inbox.choice_index, 0);
    assert_eq!(app.inbox.prompt_scroll, 0);
    app.key(enter());
    assert!(app.pending.is_none());
    assert!(screen(&mut app, 40, 22).contains("› 1. Choice A"));
    app.key(code(CrosstermKeyCode::Down));
    assert!(screen(&mut app, 40, 22).contains("› 2. Choice B"));
    app.key(enter());
    assert_eq!(
        answer(&mut app, "choices").0,
        json!({"action":"accept","content":{"answer":"B"}})
    );
}

#[test]
fn unconfirmed_or_stale_admission_is_not_replayed() {
    let mut app = app();
    let original = text_request("A", "agent-a");
    app.inbox.requests = vec![original.clone()];
    app.open_request_by_id(&"A".into());
    app.paste(" local reply");
    app.key(enter());
    let changed = with_message(original, "Changed request");
    app.apply_snapshot(Ok(snapshot(vec![changed.clone()])));
    assert!(
        app.pending.is_none(),
        "drop stale staged answer before dispatch"
    );
    let updated = screen(&mut app, 54, 28);
    assert!(updated.contains("REQUEST · REVIEW"), "{updated}");
    app.key(enter()); // Review changed details, not send.
    assert!(app.pending.is_none());
    app.key(enter());
    let (_, revision) = answer(&mut app, "A");
    app.complete(Completion::Responded {
        agent: "agent-a".into(),
        id: "A".into(),
        revision,
        result: Err(OperationError::Unconfirmed("receipt lost".into())),
    });
    assert!(app.issue_origins().next().is_some());
    app.apply_snapshot(Ok(snapshot(vec![changed])));
    app.open_request_by_id(&"A".into());
    app.key(enter());
    app.key(ctrl('x'));
    assert!(app.pending.is_none());
    assert_eq!(app.inbox.editor.text(), "default-A local reply");
}

#[test]
fn inbox_owns_every_row_and_confirmed_receipt_keeps_chat_draft_private() {
    for (width, height) in INBOX_SIZES {
        let mut app = app();
        app.editor.set_text("private composer text");
        app.inbox.requests = vec![request("A", "agent-a", json!({"type":"boolean"}))];
        assert!(app.open_request_by_id(&"A".into()));
        let detail = screen(&mut app, width, height);
        assert!(detail.contains("not the chat"), "{detail}");
        assert!(
            !detail.contains("Draft held") && !detail.contains("private composer text"),
            "{detail}"
        );
        assert!(app.hit_rects.input_rect.is_empty());
        app.key(key('y'));
        let (_, revision) = answer(&mut app, "A");
        app.complete(Completion::Responded {
            agent: "agent-a".into(),
            id: "A".into(),
            revision,
            result: Ok(()),
        });
        let receipt = screen(&mut app, width, height);
        for text in ["Answer accepted", "No new chat message was sent", "From "] {
            assert!(
                receipt.contains(text),
                "{width}x{height} missing {text}: {receipt}"
            );
        }
        for text in [
            "Space commands",
            "Draft held",
            "private composer text",
            "Enter answer",
        ] {
            assert!(!receipt.contains(text), "unexpected {text}: {receipt}");
        }
        assert!(
            receipt
                .lines()
                .last()
                .is_some_and(|line| line.contains("Esc back"))
        );
        assert_eq!(app.editor.text(), "private composer text");
        app.key(enter());
        assert!(app.pending.is_none());
    }
}

#[test]
fn inferred_arrow_taps_do_not_release_the_enter_that_opened_a_request() {
    use CrosstermKeyCode::{Down, Right};
    for (arrow, modifiers, request) in [
        (Down, KeyModifiers::NONE, "A"),
        (Right, KeyModifiers::ALT, "B"),
    ] {
        let mut app = app();
        app.inbox.requests = vec![text_request("A", "agent-a"), text_request("B", "agent-b")];
        app.open_inbox();
        app.key(enter());
        app.key(KeyEvent::new_with_kind(
            arrow,
            modifiers,
            KeyEventKind::Repeat,
        ));
        assert_eq!(app.inbox_detail_id(), Some(&RequestId::from(request)));
        app.key(enter()); // A legacy CR can be the tail of the first Enter.
        assert!(app.pending.is_none());
        assert!(screen(&mut app, 54, 28).contains("Pause or release Enter"));
    }
}

#[test]
fn legacy_enter_burst_extends_the_review_gap_and_release_allows_default() {
    let mut app = app();
    app.inbox.requests = vec![request("exact", "agent-a", json!({"type":"boolean"}))];
    app.open_inbox();
    app.key(enter());
    app.key(enter());
    app.key(enter());
    assert!(app.pending.is_none());
    assert!(screen(&mut app, 54, 28).contains("Pause or release Enter"));
    let start = Instant::now();
    let half = LEGACY_REVIEW_QUIET / 2;
    app.inbox_review_enter(start);
    assert!(app.inbox_enter_waits(start + half));
    assert!(app.inbox_enter_waits(start + LEGACY_REVIEW_QUIET));
    assert!(!app.inbox_enter_waits(start + LEGACY_REVIEW_QUIET * 2));
    app.inbox_review_enter(Instant::now());
    app.key(KeyEvent::new_with_kind(
        CrosstermKeyCode::Enter,
        KeyModifiers::empty(),
        KeyEventKind::Release,
    ));
    app.key(enter());
    assert_eq!(
        answer(&mut app, "exact").0,
        json!({"action": "accept", "content": {"answer": true}})
    );
}

#[test]
fn inactive_closed_answer_is_available_only_as_copyable_saved_text() {
    let mut app = app();
    app.inbox.requests = vec![text_request("A", "agent-a"), text_request("B", "agent-b")];
    app.open_request_by_id(&"A".into());
    app.paste(" archived A");
    app.key(alt_arrow(CrosstermKeyCode::Right));
    app.close_inbox_request(&"agent-a".into(), &"A".into(), CloseOutcome::Expired);
    assert_eq!(app.inbox_detail_id(), Some(&"B".into()));
    assert!(!screen(&mut app, 54, 28).contains("archived A"));
    app.key(code(CrosstermKeyCode::Esc));
    app.key(code(CrosstermKeyCode::Esc)); // leave insert then back, if needed
    if app.focus != Focus::Inbox {
        app.open_inbox();
    }
    let list = screen(&mut app, 54, 28);
    assert!(list.contains("r saved"), "{list}");
    app.key(key('r'));
    let saved = screen(&mut app, 54, 28);
    assert!(
        saved.contains("Request expired") && saved.contains("default-A archived A"),
        "{saved}"
    );
    app.key(enter());
    app.key(ctrl('x'));
    assert!(app.pending.is_none());
    assert!(!app.open_request_by_id(&"A".into()));
}

#[test]
fn missing_custom_successor_never_exposes_unrelated_request_for_submit() {
    let mut app = app();
    app.inbox.requests = vec![text_request("A", "agent-a"), text_request("B", "agent-b")];
    app.open_request_by_id(&"A".into());
    app.inbox.awaiting_custom_step = Some(("agent-a".into(), "A".into()));
    app.close_inbox_request(&"agent-a".into(), &"A".into(), CloseOutcome::Answered);
    assert_eq!(app.inbox.request, Some("A".into()));
    app.key(enter());
    assert!(app.pending.is_none());
    app.end_custom_answer_wait();
    assert!(!app.inbox.detail_open);
    app.key(enter());
    app.key(enter());
    assert_eq!(app.inbox_detail_id(), Some(&"B".into()));
    assert!(app.pending.is_none());
}

#[test]
fn request_composition_sections_and_actions_fit_phone_buffers() {
    for (width, height) in [(40, 22), (54, 28)] {
        let mut app = app();
        app.inbox.requests = vec![permission(json!([
            {"optionId":"grant", "name":"Allow once", "kind":"allow_once"},
            {"optionId":"deny", "name":"Deny", "kind":"reject_once"}
        ]))];
        assert!(app.open_request_by_id(&"permission".into()));

        let buffer = paint(&mut app, width, height);
        let rendered = buffer_rows(&buffer).join("\n");
        let request = row_index(&buffer, "REQUEST");
        let from = row_index(&buffer, "From agent-b");
        let question = row_index(&buffer, "Question");
        let scope = row_index(&buffer, "Scope");
        let path = row_index(&buffer, "Path:");
        let answer = row_index(&buffer, "Your answer");
        let choice = row_index(&buffer, "Allow once");
        let actions = row_index(&buffer, "Actions");
        let controls = row_index(&buffer, "decline");

        for text in [
            "REQUEST · OPEN",
            "From agent-b",
            "Permission",
            "Question",
            "Allow Write the preview?",
            "Scope",
            "Path: /docs/staging/report.md",
            "Your answer",
            "Deny is a decision.",
            "Deny once",
            "Actions",
            "decline",
        ] {
            assert!(
                rendered.contains(text),
                "{width}x{height}: missing {text:?}: {rendered}"
            );
        }
        assert_eq!(cell_at_text(&buffer, "REQUEST").fg, theme::ACCENT_COLOR);
        assert_eq!(cell_at_text(&buffer, "Permission").fg, theme::ACCENT_COLOR);
        assert!(
            cell_at_text(&buffer, "REQUEST")
                .modifier
                .contains(Modifier::BOLD)
        );
        assert!(request < from && from < question && question < scope);
        assert!(scope < path && path < answer && answer < choice);
        assert!(choice < actions && actions < controls);
        assert!(
            app.hit_rects.inbox_prompt.y <= from,
            "wheel over the pinned context scrolls only the prompt"
        );
        assert!(u32::from(path) < u32::from(app.hit_rects.inbox_prompt.bottom()));
        assert!(app.hit_rects.inbox_prompt.bottom() <= app.hit_rects.inbox_choices.y);
        assert!(app.hit_rects.inbox_choices.height > 0);
    }
}

#[test]
fn text_composer_is_a_separate_answer_section_at_phone_sizes() {
    for (width, height) in [(40, 22), (54, 28)] {
        let mut app = app();
        app.inbox.requests = vec![with_message(
            text_request("draft", "agent-a"),
            "Explain the result",
        )];
        assert!(app.open_request_by_id(&"draft".into()));
        app.paste(" local edit");

        let buffer = paint(&mut app, width, height);
        let question = row_index(&buffer, "Question");
        let prompt = row_index(&buffer, "Explain the result");
        let answer = row_index(&buffer, "Your answer");
        let editor = row_index(&buffer, "default-draft local edit");
        let actions = row_index(&buffer, "Actions");
        assert!(question < prompt && prompt < answer && answer < editor && editor < actions);
        assert!(app.hit_rects.inbox_prompt.bottom() <= u32::from(editor) as u16);
        assert!(app.hit_rects.inbox_choices.is_empty());
        assert!(buffer_rows(&buffer).join("\n").contains("REQUEST · OPEN"));
    }
}
