use super::*;
use crate::app::imports::ImportTarget;
use crate::worker::Feed;
use crossterm::event::KeyModifiers;
use demi_protocol::attachment::{AttachmentDraft, AttachmentRef, MAX_FILES};
use std::sync::mpsc;

fn project() -> (App, mpsc::Sender<Feed>) {
    let mut app = app();
    let (feed, rx) = mpsc::channel();
    app.link.feed = Some(rx);
    app.apply_attachment_generation(Some("cache".into()));
    app.set_project_files_available(true);
    keys(&mut app, " n");
    (app, feed)
}

fn file(n: usize) -> AttachmentRef {
    AttachmentRef {
        id: format!("opaque-{n}"),
        name: format!("read-{n}.md"),
        bytes: 10,
    }
}

fn draft(target: &ImportTarget) -> &AttachmentDraft {
    let ImportTarget::Project { draft, .. } = target else {
        panic!("not a project")
    };
    draft
}

fn attach(app: &mut App, n: usize) -> ImportTarget {
    paint(app, 40, 22);
    let target = app.project_import_target().expect("project insertion");
    assert!(app.append_project_refs(&target, vec![file(n)]));
    target
}

fn remove(app: &mut App) {
    app.key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::ALT));
}

fn release(app: &mut App) {
    app.key(KeyEvent::new_with_kind(
        KeyCode::Enter,
        KeyModifiers::NONE,
        KeyEventKind::Release,
    ));
}

#[test]
fn only_painted_insert_authorizes_the_current_visit_not_a_chat_or_repository() {
    let (mut app, _feed) = project();
    assert!(app.project_import_target().is_none());
    assert!(app.attachment_import_target().is_none());
    paint(&mut app, 40, 22);
    app.set_project_files_available(false);
    assert!(app.project_import_target().is_none());
    app.set_project_files_available(true);
    let first = app.project_import_target().unwrap();
    assert_eq!(draft(&first).id.0, "director");
    assert_eq!(draft(&first).draft_id.len(), 26);
    assert!(draft(&first).authority.is_none());
    app.agents.push(app.agents[0].clone());
    assert!(app.project_import_target().is_none(), "ambiguous root");
    app.observe_attachment_context();
    app.agents.pop();
    assert!(!app.append_project_refs(&first, vec![file(1)]));
    app.open_project_repository_field();
    paint(&mut app, 40, 22);
    assert!(app.painted_project_input().is_none());
    assert!(app.project_import_target().is_none());
    esc(&mut app);
    let first = attach(&mut app, 1);
    assert!(!app.has_attachment_refs(&draft(&first).id));
    assert_eq!(app.exit_project_prompt_drafts().len(), 1);
    esc(&mut app);
    paint(&mut app, 40, 22);
    assert!(app.project_import_target().is_none());
    esc(&mut app);
    assert!(!paint(&mut app, 40, 22).contains("read-1.md"));
    app.open_project_desk();
    assert!(paint(&mut app, 40, 22).contains("n resume project draft"));
    keys(&mut app, "n");
    assert!(app.project_import_target().is_none(), "old paint");
    for (cols, rows) in [(40, 22), (54, 28), (120, 24)] {
        let page = paint(&mut app, cols, rows);
        assert!(
            page.contains("1 file · Alt+d remove · read-1.md") && page.contains("Enter send"),
            "{page}"
        );
    }
    assert!(!app.append_project_refs(&first, vec![file(2)]));
    let resumed = app.project_import_target().unwrap();
    assert_eq!(draft(&resumed), draft(&first));
    assert!(!app.append_project_refs(&resumed, vec![file(1)]));
    assert!(!app.append_project_refs(&resumed, vec![file(2), file(2)]));
    assert!(!app.append_project_refs(&resumed, (2..=MAX_FILES + 1).map(file).collect()));
    assert!(app.append_project_refs(&resumed, (2..=MAX_FILES).map(file).collect()));
    assert!(paint(&mut app, 40, 22).contains("8 files"));
    assert!(app.project_import_target().is_none());
}

#[test]
fn files_share_the_stashed_and_uncertain_mcp_draft() {
    let (mut app, _feed) = project();
    app.set_project_mcp_available(true);
    let target = attach(&mut app, 1);
    app.open_project_mcp(false);
    super::mcp::finish(&mut app, None, super::mcp::catalog());
    paint(&mut app, 40, 22);
    keys(&mut app, " ");
    paint(&mut app, 40, 22);
    keys(&mut app, " ");
    esc(&mut app);
    app.stash_project_prompt();
    assert!(!app.project_has_files());
    assert!(!paint(&mut app, 40, 22).contains("mcp 0/2"));
    app.stash_project_prompt();
    assert!(paint(&mut app, 40, 22).contains("mcp 0/2"));
    let (params, key) = create(&mut app, "Use this file.");
    assert_eq!(params.files.as_ref().unwrap().draft, *draft(&target));
    assert!(params.mcp.as_ref().unwrap().servers.is_empty());
    app.project_create_done(
        key.clone(),
        Err(OperationError::Unconfirmed("Unknown".into())),
    );
    let held = paint(&mut app, 40, 22);
    assert!(
        held.contains("mcp 0/2") && held.contains("1 file in first prompt"),
        "{held}"
    );
    release(&mut app);
    enter(&mut app);
    assert!(app.pending.is_none());
    assert!(
        matches!(app.project_create_status_work(), Some(Work::DeskRead(DeskRead::ProjectCreateStatus(check))) if check == key)
    );
}

#[test]
fn stash_moves_a_file_only_draft_and_success_retires_only_the_other_opening() {
    let (mut app, _feed) = project();
    let first = attach(&mut app, 1);
    app.stash_project_prompt();
    assert_eq!(app.project_file_drafts(), [draft(&first).clone()]);
    assert!(!app.project_has_files());
    let second = attach(&mut app, 2);
    assert_ne!(draft(&first), draft(&second));
    assert_eq!(app.project_file_drafts().len(), 2);
    app.stash_project_prompt(); // cannot overwrite either draft
    let (params, key) = create(&mut app, "");
    assert_eq!(params.text, "");
    let files = params.files.unwrap();
    assert_eq!(files.draft, *draft(&second));
    assert_eq!(files.attachments, [file(2).id]);
    app.project_create_done(key.clone(), Ok(receipt(&key)));
    app.link.lists_due = false;
    assert_eq!(app.project_file_drafts(), [draft(&first).clone()]);
    keys(&mut app, "d");
    app.stash_project_prompt();
    assert!(paint(&mut app, 40, 22).contains("read-1.md"));
    assert!(!app.append_project_refs(&first, vec![file(3)]));
    assert!(!app.append_project_refs(&second, vec![file(3)]));
    let restored = app.project_import_target().unwrap();
    assert_eq!(draft(&restored), draft(&first));
    remove(&mut app);
    assert!(app.project_file_drafts().is_empty());
    paint(&mut app, 40, 22);
    let fresh = app.project_import_target().unwrap();
    assert_ne!(draft(&fresh), draft(&restored));
    assert!(!app.append_project_refs(&restored, vec![file(1)]));
}

#[test]
fn start_refusal_follows_the_stashed_prompt_repository_and_files() {
    let (mut app, _feed) = project();
    app.paste("/repo /tmp/root");
    enter(&mut app);
    release(&mut app);
    attach(&mut app, 1);
    let (params, key) = create(&mut app, "Inspect");
    assert_eq!(params.repository.as_deref(), Some("/tmp/root"));
    app.project_create_done(
        key,
        Err(OperationError::Refused("invalid repository".into())),
    );
    assert!(paint(&mut app, 40, 22).contains("Start refused"));

    app.stash_project_prompt();
    app.paste("Another request");
    for (cols, rows) in [(40, 22), (54, 28), (120, 24)] {
        let page = paint(&mut app, cols, rows);
        assert!(page.contains("Repository · none"), "{page}");
        for stale in [
            "Start refused",
            "invalid repository",
            "/tmp/root",
            "read-1.md",
        ] {
            assert!(!page.contains(stale), "{page}");
        }
    }
    app.project_draft_edit(|editor| editor.set_text(""));
    app.stash_project_prompt();
    app.paste(" again"); // clear the restore confirmation
    let page = paint(&mut app, 40, 22);
    for cue in [
        "Start refused",
        "invalid repository",
        "/tmp/root",
        "read-1.md",
    ] {
        assert!(page.contains(cue), "{page}");
    }
}

#[test]
fn stale_generation_or_expired_stash_never_falls_back_to_caption_only() {
    for expired in [true, false] {
        let (mut app, _feed) = project();
        let first = attach(&mut app, 1);
        app.paste("Keep me");
        app.stash_project_prompt();
        if expired {
            app.expire_project_files(draft(&first));
        } else {
            app.apply_attachment_generation(Some("other".into()));
            app.apply_attachment_generation(Some("cache".into()));
        }
        assert!(app.project_file_drafts().is_empty());
        app.stash_project_prompt();
        let page = paint(&mut app, 40, 22);
        for cue in ["Files expired · Alt+d remove", "Keep me", "read-1.md"] {
            assert!(page.contains(cue), "{page}");
        }
        assert!(!page.contains("Enter send"));
        assert!(app.project_import_target().is_none());
        enter(&mut app);
        assert!(app.pending.is_none());
        remove(&mut app);
        let (params, _) = create(&mut app, "");
        assert!(params.files.is_none());
        assert_eq!(params.text, "Keep me");
    }
}

#[test]
fn commands_refusal_and_held_enter_never_start_or_replay_an_unreviewed_opening() {
    let (mut app, _feed) = project();
    let first = attach(&mut app, 1);
    for command in [
        "/new",
        "/skill:abc/path",
        "!echo hello",
        "/model inherit",
        "/thinking inherit",
        "/repo /tmp/root",
    ] {
        app.project_draft_edit(|editor| editor.set_text(command));
        paint(&mut app, 40, 22);
        enter(&mut app);
        paint(&mut app, 40, 22);
        enter(&mut app); // held legacy Enter following a local command
        release(&mut app);
        assert!(app.pending.is_none(), "{command}");
        assert_eq!(app.project_file_drafts(), [draft(&first).clone()]);
    }
    assert_eq!(app.project_draft_repository(), Some("/tmp/root"));
    app.paste("Opening caption");
    paint(&mut app, 40, 22);
    let target = app.project_import_target().unwrap();
    assert!(app.append_project_refs(&target, vec![file(2)]));
    enter(&mut app); // newly appended file wasn't painted
    assert!(app.pending.is_none());
    release(&mut app);
    let (params, key) = create(&mut app, "");
    assert_eq!(params.text, "Opening caption");
    assert_eq!(params.repository.as_deref(), Some("/tmp/root"));
    assert_eq!(
        params.files.as_ref().unwrap().attachments,
        [file(1).id, file(2).id]
    );
    assert!(app.project_create_dispatchable(&params));
    let mut forged = params.clone();
    forged.files.as_mut().unwrap().attachments.swap(0, 1);
    assert!(!app.project_create_dispatchable(&forged));
    forged.files = None;
    assert!(!app.project_create_dispatchable(&forged));
    assert!(!app.append_project_refs(&target, vec![file(3)]));
    assert!(paint(&mut app, 40, 22).contains("2 files in first prompt"));
    app.project_create_done(
        key.clone(),
        Err(OperationError::Refused("invalid repository".into())),
    );
    let page = paint(&mut app, 40, 22);
    assert!(
        page.contains("2 files")
            && page.contains("Opening caption")
            && page.contains("Start refused"),
        "{page}"
    );
    enter(&mut app);
    assert!(app.pending.is_none(), "held Enter retried refused Start");
    release(&mut app);
    assert!(!app.append_project_refs(&target, vec![file(3)]));
    let (retry, check) = create(&mut app, "");
    assert_ne!(retry.operation_id, params.operation_id);
    assert_eq!(retry.files, params.files);
    app.project_create_done(key.clone(), Ok(receipt(&key))); // late earlier success
    assert_eq!(app.project_file_drafts().len(), 1);
    app.project_create_done(
        check.clone(),
        Err(OperationError::Unconfirmed("offline".into())),
    );
    release(&mut app);
    remove(&mut app);
    app.stash_project_prompt();
    app.paste("do not mutate");
    let page = paint(&mut app, 40, 22);
    assert!(
        page.contains("2 files in first prompt")
            && page.contains("no resend")
            && !page.contains("do not mutate"),
        "{page}"
    );
    assert_eq!(app.project_file_drafts().len(), 1);
    enter(&mut app);
    assert!(app.pending.is_none());
    assert!(
        matches!(app.project_create_status_work(), Some(Work::DeskRead(DeskRead::ProjectCreateStatus(k))) if k == check)
    );
    app.project_create_status_done(
        check.clone(),
        Ok(DeskReadResult::ProjectCreateStatus(Some(receipt(&check)))),
    );
    assert!(app.project_file_drafts().is_empty());
    assert!(app.pending.is_none());
}
