use super::*;
use demi_protocol::agent::Role;
use demi_protocol::authority::{ProjectAuthority, ProjectHandler};
use demi_protocol::daemon::Notification;
use demi_protocol::project::{BlockedHandoff, HandoffTarget};

fn lead(id: &str, turn: u32, handler: ProjectHandler) -> AgentRow {
    let mut lead = tree_agent(id, id, Some("root"));
    let authority = ProjectAuthority {
        lead_id: id.into(),
        director_id: "root".into(),
        handler,
        revision: 7,
    };
    lead.project_authority = Some(authority.clone());
    lead.blocked_handoff = Some(BlockedHandoff {
        target: HandoffTarget {
            authority,
            turn,
            delivery_id: format!("delivery-{id}-{turn}").as_str().into(),
        },
        body: format!("Choose an environment for {id}."),
        private: handler == ProjectHandler::Owner,
        truncated: false,
    });
    lead
}

fn roster(leads: Vec<AgentRow>, requests: Vec<InteractionRequest>) -> Snapshot {
    let mut root = row("root");
    root.role = Role::Director;
    Snapshot {
        agents: std::iter::once(root).chain(leads).collect(),
        primary_director_id: Some("root".into()),
        project_authority_available: true,
        live_handoff_available: true,
        requests,
        ..Snapshot::default()
    }
}

fn owner(leads: Vec<AgentRow>, requests: Vec<InteractionRequest>) -> App {
    let mut app = app();
    app.link.state = Link::Up;
    app.apply_snapshot(Ok(roster(leads, requests)));
    app
}

fn review(app: &mut App) -> String {
    app.key(enter());
    screen(app, 40, 22)
}

fn compose(app: &mut App, text: &str) {
    app.open_inbox();
    assert!(review(app).contains("r Reply"));
    app.key(key('r'));
    app.paste(text);
    let rendered = screen(app, 40, 22);
    assert!(
        rendered.contains(text) && rendered.contains("send"),
        "{rendered}"
    );
}

#[test]
fn mixed_inbox_preserves_native_and_chat_drafts_and_open_lead_consumes_nothing() {
    for (w, h) in [(40, 22), (54, 28), (120, 24)] {
        let lead = lead("Beacon", 3, ProjectHandler::Director);
        let mut app = owner(vec![lead], vec![text_request("native", "root")]);
        app.editor.set_text("General draft");
        app.desk_open_chat("Beacon".into());
        app.editor.set_text("lead draft");
        app.desk_open_chat("root".into());
        let chat = screen(&mut app, w, h);
        assert_eq!(chat.matches("Inbox 2").count(), 1, "{chat}");
        type_text(&mut app, " i");
        let list = screen(&mut app, w, h);
        for text in [
            "2 open",
            "native",
            "Beacon",
            "Handoff",
            "Director · General",
        ] {
            assert!(list.contains(text), "missing {text}: {list}");
        }
        assert!(!list.contains("not verified"));
        app.key(enter());
        app.paste(" answer");
        app.key(alt_arrow(CrosstermKeyCode::Right));
        let detail = screen(&mut app, w, h);
        for text in [
            "Blocked handoff · turn 3",
            "Lead: Beacon",
            "Handler: root · delegated",
            "Choose an environment",
            "o Open lead",
            "r Reply",
            "d Dismiss",
            "Esc back",
        ] {
            assert!(detail.contains(text), "missing {text}: {detail}");
        }
        app.key(ctrl('x'));
        app.key(enter());
        app.key(key('r'));
        type_text(&mut app, "reply with spaces");
        let reply = screen(&mut app, w, h);
        for text in [
            "new message",
            "Director may see",
            "reply with spaces",
            "send",
        ] {
            assert!(reply.contains(text), "missing {text}: {reply}");
        }
        app.key(alt_arrow(CrosstermKeyCode::Left));
        assert_eq!(app.inbox.editor.text(), "default-native answer");
        app.key(alt_arrow(CrosstermKeyCode::Right));
        assert_eq!(app.inbox.editor.text(), "reply with spaces");
        assert_eq!(app.exit_request_drafts().len(), 2);
        screen(&mut app, w, h);
        app.key(key('o'));
        assert_eq!(app.focus, Focus::Transcript);
        assert_eq!(app.selected, Some("Beacon".into()));
        assert_eq!(app.editor.text(), "lead draft");
        assert_eq!(
            app.drafts[&AgentId::from("root")].editor.text(),
            "General draft"
        );
        assert!(app.pending.is_none());
        assert_eq!(app.inbox_count(), 2);
        app.open_inbox();
        app.key(enter());
        screen(&mut app, w, h);
        app.key(key('r'));
        assert_eq!(app.inbox.editor.text(), "reply with spaces");
    }
}

#[test]
fn unrelated_feed_and_reorder_keep_exact_reply_only_explicit_enter_sends() {
    let beacon = lead("Beacon", 3, ProjectHandler::Owner);
    let target = beacon.blocked_handoff.as_ref().unwrap().target.clone();
    let comet = lead("Comet", 4, ProjectHandler::Director);
    let mut app = owner(vec![beacon.clone()], vec![]);
    compose(&mut app, "Use staging");
    app.notify(Notification::Row(comet.clone()));
    app.apply_snapshot(Ok(roster(
        vec![comet, beacon],
        vec![text_request("native", "root")],
    )));
    assert_eq!(app.inbox.index, 2);
    assert_eq!(app.inbox.editor.text(), "Use staging");
    let rendered = screen(&mut app, 40, 22);
    assert!(
        rendered.contains("turn 3 · private") && rendered.contains("you · direct work"),
        "{rendered}"
    );
    app.key(repeat(CrosstermKeyCode::Enter));
    app.key(KeyEvent::new(CrosstermKeyCode::Enter, KeyModifiers::ALT));
    assert!(app.pending.is_none());
    app.key(enter());
    let Some(Work::ReplyHandoff(params)) = app.pending.take() else {
        panic!("expected explicit reply")
    };
    assert_eq!(params.target, target);
    assert_eq!(params.text, "Use staging");
    let id = app.begin_handoff(&target, true).unwrap();
    app.key(key('['));
    screen(&mut app, 40, 22);
    app.key(key('r'));
    app.paste("new local text");
    app.complete_receipt(Receipt::Handoff {
        key: ReceiptId(id.0 + 1),
        result: Ok(Some(Disposition::Sent)),
    });
    assert!(app.mutation_pending());
    app.complete_receipt(Receipt::Handoff {
        key: id,
        result: Ok(Some(Disposition::Sent)),
    });
    assert!(!app.mutation_pending());
    assert_eq!(app.inbox.editor.text(), "new local text");
    assert_eq!(app.exit_request_drafts().len(), 1);
    assert!(app.notice_text().contains("Reply sent"));
}

#[test]
fn lost_or_replaced_handoff_never_retargets_and_unsent_text_remains_recoverable() {
    for change in ["decision", "newer", "epoch", "lost"] {
        let beacon = lead("Beacon", 3, ProjectHandler::Owner);
        let mut app = owner(vec![beacon.clone()], vec![]);
        compose(&mut app, "private draft");
        let mut changed = beacon.clone();
        match change {
            "decision" => {
                changed.blocked_handoff = None;
                app.apply_snapshot(Ok(roster(
                    vec![changed],
                    vec![text_request("decision", "root")],
                )));
            }
            "newer" => app.notify(Notification::Row(lead("Beacon", 4, ProjectHandler::Owner))),
            "epoch" => {
                let authority = changed.project_authority.as_mut().unwrap();
                authority.revision += 1;
                authority.handler = ProjectHandler::Director;
                changed.blocked_handoff.as_mut().unwrap().target.authority = authority.clone();
                app.notify(Notification::Row(changed));
            }
            _ => {
                app.lost("Offline".into());
                app.link.state = Link::Up;
                app.link.connected = true;
                app.apply_snapshot(Ok(roster(vec![beacon.clone()], vec![])));
            }
        }
        let stale = screen(&mut app, 40, 22);
        assert!(
            stale.contains("read only") && stale.contains("private draft"),
            "{change}: {stale}"
        );
        app.key(ctrl('x'));
        app.key(key('r'));
        app.paste("wrong");
        app.key(key('d'));
        app.key(enter());
        assert!(app.pending.is_none());
        assert_eq!(app.inbox.editor.text(), "private draft");
        app.key(code(CrosstermKeyCode::Esc));
        if change != "lost" {
            let list = screen(&mut app, 40, 22);
            assert!(list.contains("saved handoff replies"), "{list}");
            app.key(key('s'));
            assert!(screen(&mut app, 40, 22).contains("private draft"));
            app.key(code(CrosstermKeyCode::Esc));
            let current = review(&mut app);
            assert!(!current.contains("private draft"), "{current}");
            if change == "epoch" {
                assert!(
                    current.contains("Take over") && !current.contains("r Reply"),
                    "{current}"
                );
            }
        }
        if change == "decision" {
            app.apply_snapshot(Ok(roster(vec![beacon], vec![])));
            app.open_inbox();
            assert!(review(&mut app).contains("r to continue"));
            app.key(key('r'));
            assert_eq!(app.inbox.editor.text(), "private draft");
        }
    }
}

#[test]
fn arrival_in_empty_inbox_and_dismiss_are_exact_and_cancellable() {
    let mut app = owner(vec![], vec![]);
    app.open_inbox();
    let mut beacon = lead("Beacon", 3, ProjectHandler::Director);
    let h = beacon.blocked_handoff.as_mut().unwrap();
    let target = h.target.clone();
    h.truncated = true;
    h.body = format!("{}\nTail of report", "Long detail\n".repeat(65));
    app.notify(Notification::Row(beacon));
    let detail = review(&mut app);
    assert!(
        detail.contains("Excerpt") && !detail.contains("Tail of report"),
        "{detail}"
    );
    for _ in 0..15 {
        app.key(code(CrosstermKeyCode::PageDown));
    }
    let tail = screen(&mut app, 40, 22);
    assert!(tail.contains("Tail of report") && tail.contains("Lead: Beacon"));
    app.key(key('d'));
    app.key(enter());
    assert!(app.pending.is_none(), "unpainted confirmation");
    let confirm = screen(&mut app, 40, 22);
    assert!(
        confirm.contains("Dismiss this turn") && confirm.contains("No message"),
        "{confirm}"
    );
    app.key(code(CrosstermKeyCode::Esc));
    assert!(app.pending.is_none());
    screen(&mut app, 40, 22);
    app.key(key('d'));
    screen(&mut app, 40, 22);
    app.key(enter());
    let Some(Work::DismissHandoff(submitted)) = app.pending.take() else {
        panic!("expected dismiss")
    };
    assert_eq!(submitted, target);
    let id = app.begin_handoff(&target, false).unwrap();
    app.notify(Notification::Row(lead(
        "Beacon",
        4,
        ProjectHandler::Director,
    )));
    app.complete_receipt(Receipt::Handoff {
        key: id,
        result: Ok(None),
    });
    let list = screen(&mut app, 40, 22);
    assert!(list.contains("1 open") && list.contains("turn 4"), "{list}");
    assert!(app.notice_text().contains("Handoff dismissed"));
}

#[test]
fn resuming_a_handoff_does_not_type_into_a_pending_replace_command() {
    for pause in [CrosstermKeyCode::Esc, CrosstermKeyCode::Tab] {
        let mut app = owner(vec![lead("Beacon", 3, ProjectHandler::Owner)], vec![]);
        compose(&mut app, "abc");
        app.key(code(CrosstermKeyCode::Esc));
        type_text(&mut app, "ghr");
        app.key(code(pause));
        if pause == CrosstermKeyCode::Esc {
            assert!(app.inbox_editor_active(), "first Esc cancels Replace");
            app.key(code(CrosstermKeyCode::Esc));
        } else {
            app.open_inbox();
            app.key(enter());
        }
        assert!(screen(&mut app, 40, 22).contains("Unsent reply"));
        app.key(key('r'));
        assert!(app.inbox.editor.is_inserting());
        assert_eq!(app.inbox.editor.text(), "abc");
    }
}

#[test]
fn trailing_enter_after_inferred_arrow_from_handoff_never_answers_native_default() {
    let mut app = owner(
        vec![lead("Atlas", 3, ProjectHandler::Director)],
        vec![request("native", "root", json!({"type":"boolean"}))],
    );
    app.open_inbox();
    app.key(key('j'));
    assert!(review(&mut app).contains("Atlas"));
    app.key(KeyEvent::new_with_kind(
        CrosstermKeyCode::Left,
        KeyModifiers::ALT,
        KeyEventKind::Repeat,
    ));
    assert_eq!(app.inbox_detail_id(), Some(&RequestId::from("native")));
    app.key(enter());
    assert!(app.pending.is_none(), "trailing CR answered the default");
    assert!(screen(&mut app, 40, 22).contains("Pause or release Enter"));
}

#[test]
fn resize_and_empty_frame_disarm_handoff_actions_until_visible_again() {
    for reply in [false, true] {
        let mut app = owner(vec![lead("Beacon", 3, ProjectHandler::Owner)], vec![]);
        if reply {
            compose(&mut app, "retained draft");
        } else {
            app.open_inbox();
            review(&mut app);
            app.key(key('d'));
            screen(&mut app, 40, 22);
        }
        app.terminal_resized();
        app.key(enter());
        assert!(app.pending.is_none());
        screen(&mut app, 40, 22);
        screen(&mut app, 40, 1);
        app.key(enter());
        assert!(app.pending.is_none());
        let visible = screen(&mut app, 40, 22);
        assert!(visible.contains(if reply {
            "retained draft"
        } else {
            "Dismiss this turn"
        }));
        app.key(enter());
        assert!(
            app.pending.is_none(),
            "legacy repeat after hidden confirmation"
        );
        app.key(KeyEvent::new_with_kind(
            CrosstermKeyCode::Enter,
            KeyModifiers::NONE,
            KeyEventKind::Release,
        ));
        app.key(enter());
        assert!(app.pending.is_some());
    }
}

#[test]
fn queued_reply_needs_authoritative_supersession_not_optimistic_removal() {
    let mut beacon = lead("Beacon", 3, ProjectHandler::Owner);
    beacon.lifecycle = Lifecycle::Parked { auto: None };
    let mut app = owner(vec![beacon.clone()], vec![]);
    compose(&mut app, "Use staging");
    assert!(screen(&mut app, 40, 22).contains("relaunches"));
    app.key(enter());
    let Some(Work::ReplyHandoff(params)) = app.pending.take() else {
        panic!("expected reply")
    };
    let id = app.begin_handoff(&params.target, true).unwrap();
    app.complete_receipt(Receipt::Handoff {
        key: id,
        result: Ok(Some(Disposition::Queued)),
    });
    assert!(app.notice_text().contains("Reply queued"));
    assert_eq!(app.inbox_count(), 1);
    assert!(app.inbox.editor.text().is_empty());
    let mut queued = beacon.clone();
    queued.lifecycle = Lifecycle::Queued;
    app.link.lists_due = false;
    app.apply_snapshot(Ok(roster(vec![queued], vec![])));
    assert!(!review(&mut app).contains("r Reply"));
    let mut held = beacon.clone();
    held.held = 1;
    app.notify(Notification::Row(held));
    assert!(screen(&mut app, 40, 22).contains("held input"));
    app.notify(Notification::Row(beacon.clone()));
    assert!(screen(&mut app, 40, 22).contains("r Reply"));
    beacon.blocked_handoff = None;
    app.notify(Notification::Row(beacon));
    assert_eq!(app.inbox_count(), 0);
}

#[test]
fn refused_and_unconfirmed_reply_keep_text_with_no_automatic_retry() {
    let beacon = lead("Beacon", 3, ProjectHandler::Owner);
    for uncertain in [true, false] {
        let mut app = owner(vec![beacon.clone()], vec![]);
        compose(&mut app, "Use staging");
        app.key(enter());
        let Some(Work::ReplyHandoff(params)) = app.pending.take() else {
            panic!("expected reply")
        };
        let id = app.begin_handoff(&params.target, true).unwrap();
        let error = if uncertain {
            OperationError::Unconfirmed("disconnected".into())
        } else {
            OperationError::Refused("not idle".into())
        };
        app.complete_receipt(Receipt::Handoff {
            key: id,
            result: Err(error),
        });
        app.apply_snapshot(Ok(roster(vec![beacon.clone()], vec![])));
        let state = screen(&mut app, 40, 22);
        assert_eq!(state.contains("r Reply"), !uncertain, "{state}");
        if uncertain {
            assert!(
                state.contains("Not confirmed") && state.contains("Use staging"),
                "{state}"
            );
            app.key(key('r'));
            app.key(enter());
        } else {
            assert!(app.notice_text().contains("Reply refused"));
        }
        assert_eq!(app.inbox.editor.text(), "Use staging");
        assert!(app.pending.is_none());
    }
}
