use super::*;
use crate::daemon::test_support::{
    daemon, director_record, install_handle, record, scratch_daemon,
};
use demi_protocol::authority::AuthorityFence;
use std::os::unix::fs::symlink;

fn draft(d: &Daemon) -> AttachmentDraft {
    // No live writer, session, launch, or project yet.
    let root = director_record(AgentId(ulid()));
    d.reg.insert_agent(&root).unwrap();
    AttachmentDraft {
        id: root.id,
        draft_id: ulid(),
        cache_generation: d.attachments.generation.clone(),
        authority: None,
    }
}

fn sibling(draft: &AttachmentDraft) -> AttachmentDraft {
    AttachmentDraft {
        draft_id: ulid(),
        ..draft.clone()
    }
}

fn begin(d: &Daemon, draft: &AttachmentDraft) -> Result<AttachmentBatch> {
    Hub::project_begin(
        d,
        ProjectAttachmentBeginParams {
            draft: draft.clone(),
            files: vec![AttachmentFile {
                name: "private-name.txt".into(),
            }],
        },
    )
}

fn commit(d: &Daemon, draft: &AttachmentDraft) -> (AttachmentBatch, ProjectAttachments) {
    let batch = begin(d, draft).unwrap();
    Hub::write(
        d,
        AttachmentWriteParams {
            import_id: batch.import_id.clone(),
            file: 0,
            data: STANDARD.encode(b"content"),
        },
    )
    .unwrap();
    let refs = Hub::commit(d, batch.clone()).unwrap();
    (
        batch,
        ProjectAttachments {
            draft: draft.clone(),
            attachments: vec![refs[0].id.clone()],
        },
    )
}

fn store<T>(d: &Daemon, f: impl FnOnce(&mut Store) -> T) -> T {
    d.attachments
        .with_store(&d.cfg.paths, false, |s| Ok(f(s)))
        .unwrap()
        .unwrap()
}

fn slot(d: &Daemon, draft: &AttachmentDraft) -> AgentId {
    store(d, |s| s.project_slot(draft).unwrap().clone())
}

fn path(d: &Daemon, slot: &AgentId) -> PathBuf {
    d.cfg.paths.cache.join(NAMESPACE).join(&slot.0)
}

fn refused(d: &Daemon, files: &ProjectAttachments) {
    assert!(matches!(
        Hub::create_project(d, files, |_| panic!("unexpected insert")),
        Err(TxError::Refused(_))
    ));
}

#[test]
fn same_root_and_draft_key_never_mix_chat_and_project_files() {
    let (_temp, d) = scratch_daemon();
    let one = draft(&d);
    assert_eq!(d.reg.primary_director().unwrap().unwrap().id, one.id);
    let two = sibling(&one);
    let peer = draft(&d);
    let worker = record(AgentId(ulid()));
    d.reg.insert_agent(&worker).unwrap();
    for bad in [
        AttachmentDraft {
            id: AgentId("../root".into()),
            ..one.clone()
        },
        AttachmentDraft {
            id: worker.id,
            ..one.clone()
        },
        AttachmentDraft {
            draft_id: "../forged".into(),
            ..one.clone()
        },
        AttachmentDraft {
            cache_generation: ulid(),
            ..one.clone()
        },
        AttachmentDraft {
            authority: Some(AuthorityFence {
                lead_id: one.id.clone(),
                revision: 1,
            }),
            ..one.clone()
        },
    ] {
        assert!(begin(&d, &bad).is_err());
    }
    assert!(!d.cfg.paths.cache.join(NAMESPACE).exists());
    let (_, project) = commit(&d, &one);
    let (_, other) = commit(&d, &two);
    let (_, peer_files) = commit(&d, &peer);
    assert_ne!(slot(&d, &one), slot(&d, &two));
    assert!(!path(&d, &one.id).exists());

    // Same draft ULID, root and generation on an actual live General writer.
    d.reg.set_lifecycle(&one.id, &Lifecycle::Running).unwrap();
    d.reg.insert_launch(&one.id, 1).unwrap();
    install_handle(
        &d,
        one.id.clone(),
        crate::agent::Handle::stub_live_writer().0,
    );
    let batch = Hub::begin(
        &d,
        AttachmentBeginParams {
            draft: one.clone(),
            writer_launch: 1,
            conversation_generation: 0,
            files: vec![AttachmentFile {
                name: "chat.txt".into(),
            }],
        },
    )
    .unwrap();
    let chat = Hub::commit(&d, batch).unwrap().remove(0);
    let mut send = AttachmentSendParams {
        draft: one.clone(),
        writer_launch: 1,
        conversation_generation: 0,
        text: String::new(),
        attachments: project.attachments.clone(),
    };
    assert!(Hub::prompt(&d, &send).is_err());
    assert!(Hub::claim(&d, &send).is_err());
    send.attachments = vec![chat.id.clone()];
    assert!(Hub::prompt(&d, &send).is_ok());
    for attachments in [
        vec![],
        vec![chat.id],
        other.attachments,
        peer_files.attachments,
        vec![project.attachments[0].clone(); 2],
        vec![ulid()],
        vec!["../bad".into()],
        (0..=MAX_FILES).map(|_| ulid()).collect(),
    ] {
        refused(
            &d,
            &ProjectAttachments {
                draft: one.clone(),
                attachments,
            },
        );
    }
    let stale = begin(&d, &one).unwrap();
    refused(&d, &project);
    d.reg
        .set_lifecycle(&one.id, &Lifecycle::Parked { auto: None })
        .unwrap();
    d.reg
        .replace_director(&one.id, &director_record(AgentId(ulid())), None, None)
        .unwrap();
    assert!(Hub::commit(&d, stale).is_err());
    refused(&d, &project);
    assert_eq!(
        Hub::retain_projects(&d, vec![one.clone()]).unwrap(),
        vec![one]
    );
}

#[test]
fn start_preserves_failed_drafts_and_claims_exact_files_even_if_commit_reply_is_unknown() {
    let (temp, d) = scratch_daemon();
    let draft = draft(&d);
    let (keep, files) = commit(&d, &draft);
    let (drop_batch, omitted) = commit(&d, &draft);
    let id = slot(&d, &draft);
    let dir = path(&d, &id);
    assert_eq!(store(&d, |s| s.index.workers[&id].usage()), (14, 2));
    assert!(matches!(
        Hub::create_project(&d, &files, |_| Err("pre-effect".into())),
        Err(TxError::Refused(_))
    ));
    assert!(matches!(
        Hub::create_project(&d, &files, |_| Err(rusqlite::Error::InvalidQuery.into())),
        Err(TxError::Sql(_))
    ));
    let mut receipt = None;
    let uncertain = Hub::create_project(&d, &files, |opening| {
        assert_eq!(opening.lead_id, id);
        d.reg.insert_agent(&record(id.clone())).unwrap();
        receipt = Some(serde_json::to_string(&opening).unwrap());
        Err(rusqlite::Error::InvalidQuery.into())
    });
    assert!(matches!(uncertain, Err(TxError::Sql(_))));
    let receipt = receipt.unwrap();
    assert!(!receipt.contains("private-name") && !receipt.contains(NAMESPACE));
    let opening: ProjectOpeningFiles = serde_json::from_str(&receipt).unwrap();
    assert_eq!(store(&d, |s| s.index.workers[&id].usage()), (7, 1));
    assert!(!dir.join(drop_batch.import_id).exists());
    let caption = "  /tmp/fixture and text";
    let prompt = Hub::project_prompt(&d, &opening, caption).unwrap();
    assert!(prompt.starts_with("Owner message:\n  /tmp/fixture and text\n\nAttached files"));
    assert!(prompt.contains(&keep.import_id));
    assert!(!prompt.contains(&draft.id.0));
    Hub::cancel(&d, keep.clone()).unwrap();
    refused(&d, &files);
    refused(&d, &omitted);
    let (fresh, _) = commit(&d, &draft);
    assert_ne!(slot(&d, &draft), id);
    refused(&d, &files);
    refused(&d, &omitted);
    Hub::cancel(&d, fresh).unwrap();
    drop(d);

    let d = daemon(temp.path());
    assert!(
        !Hub::project_prompt(&d, &opening, "")
            .unwrap()
            .contains(caption)
    );
    let mut forged = opening.clone();
    forged.selected[0].disk = "../file-0.txt".into();
    assert!(Hub::project_prompt(&d, &forged, "").is_err());
    forged = opening.clone();
    forged.files.attachments[0] = ulid();
    assert!(Hub::project_prompt(&d, &forged, "").is_err());
    let file = dir.join(keep.import_id).join("file-0.txt");
    std::fs::rename(&file, temp.path().join("old")).unwrap();
    std::fs::write(&file, "changed").unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o400)).unwrap();
    assert!(Hub::project_prompt(&d, &opening, "").is_err());
    Hub::remove(&d, &id).unwrap();
    assert!(!dir.exists());
}

#[test]
fn reservations_share_limits_and_cancel_returns_the_exact_slot() {
    let (_temp, d) = scratch_daemon();
    let a = draft(&d);
    let batches: Vec<_> = (0..MAX_PENDING)
        .map(|_| begin(&d, &sibling(&a)).unwrap())
        .collect();
    assert!(begin(&d, &a).is_err());
    for batch in batches {
        Hub::cancel(&d, batch).unwrap();
    }
    d.attachments.sweep(&d);
    assert!(store(&d, |s| s.index.workers.is_empty()));

    // Simulate four fully charged batches on one future lead without writing
    // 128 MiB. Another draft remains independent under the global limit.
    let batches: Vec<_> = (0..WORKER_BYTES / MAX_BATCH_BYTES)
        .map(|_| commit(&d, &a).0)
        .collect();
    let id = slot(&d, &a);
    store(&d, |s| {
        s.update(&d.cfg.paths, |index| {
            for batch in index.workers.get_mut(&id).unwrap().committed.values_mut() {
                batch.bytes = MAX_BATCH_BYTES;
            }
        })
        .unwrap();
    });
    assert!(begin(&d, &a).unwrap_err().contains("quota"));
    let neighbor = sibling(&a);
    let (_, files) = commit(&d, &neighbor);
    let other = slot(&d, &neighbor);
    for batch in batches {
        Hub::cancel(&d, batch).unwrap();
    }
    d.attachments.sweep(&d);
    assert!(!path(&d, &id).exists());
    assert_eq!(store(&d, |s| s.index.workers[&other].usage()), (7, 1));
    assert!(
        Hub::retain_projects(&d, vec![files.draft])
            .unwrap()
            .is_empty()
    );
}

#[test]
fn lease_renewal_never_resurrects_a_stale_draft_or_extends_an_import() {
    let (_temp, d) = scratch_daemon();
    let a = draft(&d);
    let b = sibling(&a);
    let (_, files) = commit(&d, &a);
    commit(&d, &b);
    let expired = slot(&d, &a);
    let keep = slot(&d, &b);
    let staging = begin(&d, &b).unwrap();
    assert!(begin(&d, &b).is_err());
    let old = Instant::now() - GRACE;
    store(&d, |s| {
        s.projects.get_mut(&expired).unwrap().touched = old;
        s.projects.get_mut(&keep).unwrap().touched = old + Duration::from_secs(60);
        s.pending.get_mut(&staging.import_id).unwrap().started = Instant::now() - DEADLINE;
    });
    let stale = AttachmentDraft {
        cache_generation: ulid(),
        ..b.clone()
    };
    let drafts = vec![b.clone(), a.clone(), stale.clone(), b.clone(), a.clone()];
    assert_eq!(
        Hub::retain_projects(&d, drafts).unwrap(),
        vec![a.clone(), stale]
    );
    assert!(Hub::retain_projects(&d, vec![b; MAX_WORKERS + 1]).is_err());
    assert!(store(&d, |s| s.projects[&keep].touched.elapsed()) < Duration::from_secs(60));
    refused(&d, &files);
    d.attachments.sweep(&d);
    assert!(!path(&d, &expired).exists());
    assert!(path(&d, &keep).exists());
    assert!(Hub::commit(&d, staging).is_err());
    assert_eq!(store(&d, |s| s.index.workers[&keep].usage()), (7, 1));
    Hub::remove(&d, &a.id).unwrap();
    assert!(!path(&d, &keep).exists());
}

#[test]
fn restart_sweeps_only_unregistered_reservations_and_never_follows_replacements() {
    let (temp, d) = scratch_daemon();
    let live = draft(&d);
    let gone = sibling(&live);
    let unsafe_slot = sibling(&live);
    commit(&d, &live);
    commit(&d, &gone);
    let (batch, files) = commit(&d, &unsafe_slot);
    let lead = slot(&d, &live);
    let orphan = slot(&d, &gone);
    let bad = slot(&d, &unsafe_slot);
    // Simulate a committed registry insert before the marker is cleared.
    d.reg.insert_agent(&record(lead.clone())).unwrap();
    let saved = temp.path().join("saved");
    std::fs::rename(path(&d, &bad), &saved).unwrap();
    symlink(&saved, path(&d, &bad)).unwrap();
    refused(&d, &files);
    drop(d);
    let d = daemon(temp.path());
    store(&d, |s| s.reap_projects(&d));
    assert!(path(&d, &lead).exists());
    assert!(!path(&d, &orphan).exists());
    assert!(path(&d, &bad).is_symlink());
    assert!(saved.join(&batch.import_id).join("file-0.txt").exists());
    assert_eq!(store(&d, |s| s.index.workers[&bad].usage()), (7, 1));
    std::fs::remove_file(path(&d, &bad)).unwrap();
    std::fs::rename(&saved, path(&d, &bad)).unwrap();
    d.attachments.sweep(&d);
    assert!(!path(&d, &bad).exists());
    assert!(path(&d, &lead).exists());
}
