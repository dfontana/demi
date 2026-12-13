use super::*;
use crate::app::inbox::LEGACY_REVIEW_QUIET;
use demi_protocol::interaction::CloseOutcome;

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
    for (width, height) in [(40, 22), (40, 40), (54, 28), (80, 24), (120, 24)] {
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
    for text in ["Request expired", "default-B draft B", "Draft held"] {
        assert!(view.contains(text), "{view}");
    }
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
    for (width, height) in [(40, 22), (40, 40), (54, 28), (80, 24), (120, 24)] {
        let mut app = app();
        app.editor.set_text("private composer text");
        app.inbox.requests = vec![request("A", "agent-a", json!({"type":"boolean"}))];
        assert!(app.open_request_by_id(&"A".into()));
        let detail = screen(&mut app, width, height);
        assert!(detail.contains("not the chat"), "{detail}");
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
        for text in [
            "Answer accepted",
            "No new chat message was sent",
            "From ",
            "Draft held",
        ] {
            assert!(
                receipt.contains(text),
                "{width}x{height} missing {text}: {receipt}"
            );
        }
        for text in ["Space commands", "private composer text", "Enter answer"] {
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
