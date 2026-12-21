use super::*;
use crate::worker::Completion;
use demi_protocol::conversation::{Conversation, FreshParams, FreshResult};
use ratatui::{Terminal, backend::TestBackend};

fn general() -> (App, mpsc::Sender<Feed>) {
    let (mut app, feed) = setup();
    let mut director = app.agents[0].clone();
    director.role = Role::Director;
    director.conversation = Some(Conversation {
        generation: 0,
        first_launch: 1,
        launch: 1,
        turn: 3,
    });
    app.apply_snapshot(Ok(Snapshot {
        agents: vec![director, app.agents[1].clone()],
        director_fresh_available: true,
        attachment_generation: Some("cache-1".into()),
        ..Snapshot::default()
    }));
    app.focus = Focus::Input;
    (app, feed)
}

fn rotation(app: &App) -> AgentRow {
    let mut row = app.agents[0].clone();
    row.attachment_writer = Some(2);
    row.conversation = Some(Conversation {
        generation: 1,
        first_launch: 2,
        launch: 2,
        turn: 3,
    });
    row
}

fn paint(app: &mut App) -> String {
    let mut terminal = Terminal::new(TestBackend::new(40, 22)).unwrap();
    terminal.draw(|frame| app.draw(frame)).unwrap();
    let buf = terminal.backend().buffer();
    (0..22)
        .map(|y| (0..40).map(|x| buf[(x, y)].symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

fn confirm(app: &mut App) -> (FreshParams, u64) {
    press(app, KeyCode::Enter);
    let review = paint(app);
    assert!(review.contains("Enter start fresh"), "{review}");
    raw_enter(app);
    let Some(Work::DirectorFresh { params, revision }) = app.pending.take() else {
        panic!("expected a local rotation, not a prompt")
    };
    (params, revision)
}

fn committed() -> FreshResult {
    FreshResult {
        generation: 1,
        startup_notice: None,
    }
}

#[test]
fn general_requires_a_unique_root_and_an_exact_live_conversation_witness() {
    let (mut app, _feed) = general();
    let ready = app.agents[0].clone();
    let target = attach(&mut app);
    assert!(target.draft.authority.is_none());
    assert_eq!(
        (target.conversation_generation, target.writer_launch),
        (0, 1)
    );
    for drift in [
        "parent",
        "depth",
        "ambiguous",
        "epoch",
        "launch",
        "before first",
        "no writer",
        "request",
        "attached",
        "authority",
    ] {
        let mut changed = ready.clone();
        match drift {
            "parent" => changed.parent_id = Some("agent-b".into()),
            "depth" => changed.depth = 1,
            "ambiguous" => app.agents.push(ready.clone()),
            "epoch" => changed.conversation = None,
            "launch" => changed.attachment_writer = Some(2),
            "before first" => changed.conversation.as_mut().unwrap().first_launch = 2,
            "no writer" => changed.attachment_writer = None,
            "request" => changed.open_requests = 1,
            "attached" => changed.lifecycle = Lifecycle::Attached,
            "authority" => {
                changed.project_authority = Some(ProjectAuthority {
                    lead_id: "agent-a".into(),
                    director_id: "agent-b".into(),
                    handler: ProjectHandler::Owner,
                    revision: 1,
                })
            }
            _ => unreachable!(),
        }
        app.agents[0] = changed;
        assert!(app.attachment_import_target().is_none(), "{drift}");
        assert!(
            !app.append_attachment_refs(&target, vec![file(2)]),
            "{drift}"
        );
        press(&mut app, KeyCode::Enter);
        assert!(app.pending.is_none(), "{drift}");
        assert_eq!(app.current_attachment_refs(), &[file(1)]);
        app.agents.truncate(2);
    }
    app.agents[0] = ready;
    press(&mut app, KeyCode::Enter);
    let send = take_send(&mut app);
    let params = &send.attachments.as_ref().unwrap().params;
    assert_eq!(params.draft, target.draft);
    assert_eq!(
        (params.conversation_generation, params.writer_launch),
        (0, 1)
    );
    assert!(params.text.is_empty());
    assert!(!app.history.contains_key(&send.id));
}

#[test]
fn local_new_only_consumes_the_command_and_a_held_enter_cannot_send_the_files() {
    let (mut app, _feed) = general();
    let before = attach(&mut app);
    app.paste("/new");
    let review_hint = paint(&mut app);
    assert!(review_hint.contains("Enter review /new"), "{review_hint}");
    press(&mut app, KeyCode::Enter);
    let review = paint(&mut app);
    assert!(review.contains("Files stay in your draft"), "{review}");
    assert!(app.attachment_import_target().is_none());
    press(&mut app, KeyCode::Esc);
    assert_eq!(app.editor.text(), "/new");
    assert_eq!(app.current_attachment_refs(), &[file(1)]);
    let (params, revision) = confirm(&mut app);
    app.complete(Completion::DirectorFresh {
        params,
        revision,
        result: Ok(committed()),
    });
    assert_eq!(app.editor.text(), "");
    assert_eq!(app.current_attachment_refs(), &[file(1)]);
    assert!(
        app.attachment_import_target().is_none(),
        "no replacement row yet"
    );
    assert!(!app.attachment_needs_reimport(&before.draft.id));
    assert!(!app.history.contains_key(&before.draft.id));
    app.link.lists_due = false;
    app.notify(Notification::Row(rotation(&app)));
    let fresh = paint(&mut app);
    assert!(
        fresh.contains("1 file · Alt+d remove · file-1.png"),
        "{fresh}"
    );
    assert!(!app.append_attachment_refs(&before, vec![file(2)]));
    raw_enter(&mut app); // byte-only repeat
    assert!(app.pending.is_none());
    release_enter(&mut app);
    press(&mut app, KeyCode::Enter);
    let send = take_send(&mut app);
    let params = &send.attachments.as_ref().unwrap().params;
    assert_eq!(params.draft, before.draft);
    assert_eq!(
        (params.conversation_generation, params.writer_launch),
        (1, 2)
    );
    assert!(params.text.is_empty());
    let key = app.register_send(&send);
    receipt(&mut app, &send, key, Ok(Disposition::Sent));
    assert!(app.current_attachment_refs().is_empty());
}

#[test]
fn local_new_failure_keeps_the_command_and_files_and_commit_respects_later_edits() {
    for result in [
        Err(OperationError::Refused("busy".into())),
        Err(OperationError::NotAttempted("offline".into())),
        Err(OperationError::Unconfirmed("lost receipt".into())),
        Ok(FreshResult {
            generation: 9,
            startup_notice: None,
        }),
        Ok(FreshResult {
            generation: 1,
            startup_notice: Some("startup interrupted".into()),
        }),
    ] {
        let (mut app, _feed) = general();
        let target = attach(&mut app);
        app.paste("/new");
        let (params, revision) = confirm(&mut app);
        let committed = result.as_ref().is_ok_and(|r| r.generation == 1);
        if committed {
            app.paste(" later edit");
        }
        app.complete(Completion::DirectorFresh {
            params,
            revision,
            result,
        });
        assert_eq!(
            app.editor.text(),
            if committed { "/new later edit" } else { "/new" }
        );
        assert_eq!(app.current_attachment_refs(), &[file(1)]);
        assert!(app.has_attachment_draft_identity(&target.draft));
        assert!(app.pending.is_none());
    }
}

#[test]
fn peer_rotation_retires_queued_send_and_copy_not_the_draft_or_later_retry() {
    let (mut app, feed) = general();
    let original = attach(&mut app);
    app.paste("my text");
    press(&mut app, KeyCode::Enter);
    let Some(Work::Send(stale)) = app.pending.as_ref() else {
        panic!("missing queued send")
    };
    let stale = stale.clone();
    feed.send(Feed::Note(Notification::Row(rotation(&app))))
        .unwrap();
    let (worker, calls) = fake_worker();
    app.pump(&worker);
    assert!(app.send_wait.is_none() && calls.try_recv().is_err());
    assert!(app.notice_text().contains("review the draft"));
    assert!(!app.queue(Work::Send(stale)));
    assert!(!app.append_attachment_refs(&original, vec![file(2)]));
    assert_eq!(app.editor.text(), "my text");
    assert_eq!(app.current_attachment_refs(), &[file(1)]);
    let next = app.attachment_import_target().unwrap();
    assert_eq!(next.draft, original.draft);
    assert_eq!((next.conversation_generation, next.writer_launch), (1, 2));
    assert!(app.append_attachment_refs(&next, vec![file(3)]));
    press(&mut app, KeyCode::Enter);
    let send = take_send(&mut app);
    let params = &send.attachments.as_ref().unwrap().params;
    assert_eq!(params.text, "my text");
    assert_eq!(params.attachments, [file(1).id, file(3).id]);
    assert_eq!(
        (params.conversation_generation, params.writer_launch),
        (1, 2)
    );
    let key = app.register_send(&send);
    receipt(&mut app, &send, key, Ok(Disposition::Sent));
    assert!(app.notice_text().is_empty());
    assert!(app.editor.text().is_empty() && app.current_attachment_refs().is_empty());
}

#[test]
fn held_enter_cannot_retry_an_old_refused_attachment_send_in_fresh_general() {
    for text in ["", "same caption"] {
        let (mut app, _feed) = general();
        attach(&mut app);
        app.paste(text);
        raw_enter(&mut app);
        let send = take_send(&mut app);
        let key = app.register_send(&send);
        app.notify(Notification::Row(rotation(&app)));
        receipt(
            &mut app,
            &send,
            key,
            Err(OperationError::Refused("stale".into())),
        );
        paint(&mut app);
        for _ in 0..3 {
            raw_enter(&mut app);
            assert!(app.pending.is_none());
        }
        assert_eq!(app.editor.text(), text);
        assert_eq!(app.current_attachment_refs(), &[file(1)]);
        release_enter(&mut app);
        press(&mut app, KeyCode::Enter);
        let retry = take_send(&mut app);
        let params = retry.attachments.unwrap().params;
        assert_eq!(
            (params.conversation_generation, params.writer_launch),
            (1, 2)
        );
        assert_eq!(params.text, text);
        assert_eq!(params.attachments, [file(1).id]);
    }
}

#[test]
fn same_id_relaunch_and_generation_fences_are_both_checked_independently() {
    let (mut app, _feed) = general();
    let old = attach(&mut app);
    press(&mut app, KeyCode::Enter);
    let queued = take_send(&mut app);
    let mut relaunched = app.agents[0].clone();
    relaunched.attachment_writer = Some(2);
    relaunched.conversation.as_mut().unwrap().launch = 2;
    app.notify(Notification::Row(relaunched));
    assert!(!app.queue(Work::Send(queued)));
    assert!(!app.attachment_target_is_current(&old));
    let mut target = app.attachment_import_target().unwrap();
    assert_eq!(target.draft, old.draft);
    assert_eq!(
        (target.conversation_generation, target.writer_launch),
        (0, 2)
    );
    target.conversation_generation = 1;
    assert!(!app.append_attachment_refs(&target, vec![file(2)]));
    press(&mut app, KeyCode::Enter);
    let mut queued = take_send(&mut app);
    queued
        .attachments
        .as_mut()
        .unwrap()
        .params
        .conversation_generation = 1;
    assert!(!app.queue(Work::Send(queued)));
    assert_eq!(app.current_attachment_refs(), &[file(1)]);
}

#[test]
fn old_positive_receipt_retires_only_the_submitted_refs_not_edits_or_another_notice() {
    for reset in [false, true] {
        let (mut app, _feed) = general();
        let target = attach(&mut app);
        app.paste("first");
        press(&mut app, KeyCode::Enter);
        let send = take_send(&mut app);
        let key = app.register_send(&send);
        if reset {
            app.notify(Notification::Row(rotation(&app)));
            // Even if an additional ref reached the slot, this old receipt
            // cannot retire the new ref with the original one.
            app.attachments
                .drafts
                .get_mut(&target.draft.id)
                .unwrap()
                .refs
                .push(file(2));
        }
        app.paste(" edit");
        app.notice(Severity::Error, "Separate failure");
        receipt(&mut app, &send, key, Ok(Disposition::Sent));
        assert_eq!(app.editor.text(), "first edit");
        if reset {
            assert_eq!(app.current_attachment_refs(), &[file(2)]);
            assert!(app.notice_text().contains("Files sent before reset"));
        } else {
            assert!(app.current_attachment_refs().is_empty());
            assert_eq!(app.notice_text(), "Separate failure");
        }
    }
}

#[test]
fn unconfirmed_files_survive_local_or_peer_new_until_explicit_rearm_then_enter() {
    for local in [false, true] {
        let (mut app, _feed) = general();
        let original = attach(&mut app);
        press(&mut app, KeyCode::Enter);
        let send = take_send(&mut app);
        let key = app.register_send(&send);
        if !local {
            app.notify(Notification::Row(rotation(&app)));
        }
        receipt(
            &mut app,
            &send,
            key,
            Err(OperationError::Unconfirmed("interrupted".into())),
        );
        assert!(app.chat_draft_is_unconfirmed());
        if local {
            app.paste("/new");
            let (params, revision) = confirm(&mut app);
            release_enter(&mut app);
            app.notify(Notification::Row(rotation(&app)));
            app.complete(Completion::DirectorFresh {
                params,
                revision,
                result: Ok(committed()),
            });
        }
        assert!(app.editor.text().is_empty());
        assert!(app.chat_draft_is_unconfirmed());
        assert_eq!(app.current_attachment_refs(), &[file(1)]);
        assert!(app.attachment_import_target().is_none());
        press(&mut app, KeyCode::Enter);
        let review = paint(&mut app);
        assert!(review.contains("Earlier conversation"), "{review}");
        assert!(review.contains("1 file attached"), "{review}");
        assert!(app.pending.is_none());
        press(&mut app, KeyCode::Char('r'));
        assert!(app.pending.is_none() && !app.chat_draft_is_unconfirmed());
        press(&mut app, KeyCode::Enter);
        let retry = take_send(&mut app);
        let params = &retry.attachments.as_ref().unwrap().params;
        assert_eq!(params.draft, original.draft);
        assert_eq!(
            (params.conversation_generation, params.writer_launch),
            (1, 2)
        );
    }
}

#[test]
fn demotion_preserves_the_epoch_but_cannot_repurpose_director_refs() {
    let (mut app, _feed) = general();
    app.notify(Notification::Row(rotation(&app)));
    let old = attach(&mut app);
    let mut demoted = app.agents[0].clone();
    demoted.role = Role::Worker;
    app.notify(Notification::Row(demoted));
    app.focus = Focus::Input;
    assert!(app.attachment_needs_reimport(&old.draft.id));
    assert!(app.attachment_import_target().is_none());
    press(&mut app, KeyCode::Enter);
    assert!(app.pending.is_none());
    assert!(app.remove_last_attachment());
    let next = attach(&mut app);
    assert_ne!(next.draft, old.draft);
    assert_eq!(next.conversation_generation, 1);
    press(&mut app, KeyCode::Enter);
    assert_eq!(
        take_send(&mut app)
            .attachments
            .unwrap()
            .params
            .conversation_generation,
        1
    );
}
