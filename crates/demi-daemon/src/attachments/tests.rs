use super::*;
use crate::daemon::test_support::{
    daemon, director_record, install_handle, record, rotate_stub_director, scratch_daemon,
};
use std::os::unix::fs::symlink;

fn draft(d: &Daemon) -> AttachmentDraft {
    live_draft(d, record(AgentId(ulid())))
}

fn live_draft(d: &Daemon, mut agent: crate::registry::AgentRecord) -> AttachmentDraft {
    let id = agent.id.clone();
    agent.lifecycle = Lifecycle::Running;
    d.reg.insert_agent(&agent).unwrap();
    d.reg.insert_launch(&id, 1).unwrap();
    install_handle(d, id.clone(), crate::agent::Handle::stub_live_writer().0);
    AttachmentDraft {
        id,
        draft_id: ulid(),
        cache_generation: d.attachments.generation.clone(),
        authority: None,
    }
}

fn begin(d: &Daemon, draft: &AttachmentDraft, names: &[&str]) -> AttachmentBatch {
    Hub::begin(
        d,
        AttachmentBeginParams {
            writer_launch: d.reg.latest_launch(&draft.id).unwrap().unwrap().n,
            conversation_generation: d.reg.conversation(&draft.id).unwrap().generation,
            draft: draft.clone(),
            files: names
                .iter()
                .map(|name| AttachmentFile {
                    name: (*name).into(),
                })
                .collect(),
        },
    )
    .unwrap()
}

fn chunk(batch: &AttachmentBatch, file: u8, bytes: &[u8]) -> AttachmentWriteParams {
    AttachmentWriteParams {
        import_id: batch.import_id.clone(),
        file,
        data: STANDARD.encode(bytes),
    }
}

fn leaf(d: &Daemon, draft: &AttachmentDraft) -> PathBuf {
    d.cfg.paths.cache.join(NAMESPACE).join(&draft.id.0)
}

#[test]
fn batch_commit_exposes_only_complete_exact_draft_refs() {
    let (_tmp, d) = scratch_daemon();
    let draft = draft(&d);
    let batch = begin(
        &d,
        &draft,
        &["../../cache\u{001b}.png", "odd\u{202e} name.txt"],
    );
    Hub::write(&d, chunk(&batch, 0, b"one")).unwrap();
    Hub::write(&d, chunk(&batch, 1, b"two")).unwrap();
    let pending_id = d
        .attachments
        .store
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .pending[&batch.import_id]
        .files[0]
        .reference
        .id
        .clone();
    let mut send = AttachmentSendParams {
        writer_launch: 1,
        conversation_generation: 0,
        draft: draft.clone(),
        text: String::new(),
        attachments: vec![pending_id.clone()],
    };
    assert!(Hub::prompt(&d, &send).is_err());
    let refs = Hub::commit(&d, batch.clone()).unwrap();
    // Straggling import messages must not revoke a committed draft.
    assert!(Hub::write(&d, chunk(&batch, 0, b"late")).is_err());
    assert!(Hub::commit(&d, batch.clone()).is_err());
    assert_eq!(refs[0].id, pending_id);
    assert_eq!(refs[0].bytes, 3);
    assert_eq!(refs[0].name, ".._.._cache_.png");
    assert_eq!(refs[1].name, "odd_ name.txt");
    let bytes = std::fs::read(leaf(&d, &draft).join(&batch.import_id).join("file-0.png")).unwrap();
    assert_eq!(bytes, b"one");
    let prompt = Hub::prompt(&d, &send).unwrap();
    assert!(prompt.starts_with("Attached files"));
    assert!(prompt.contains("file-0.png"));
    assert!(!prompt.contains(&refs[0].name));
    send.attachments.push(pending_id);
    assert!(Hub::prompt(&d, &send).is_err());
    send.attachments.pop();
    send.draft.draft_id = ulid();
    assert!(Hub::prompt(&d, &send).is_err());
    send.draft = draft.clone();
    send.draft.cache_generation = ulid();
    assert!(Hub::prompt(&d, &send).is_err());
    send.draft = draft;
    send.draft.id = AgentId(ulid());
    assert!(Hub::prompt(&d, &send).is_err());
}

#[test]
fn every_import_step_requires_the_same_known_headless_writer() {
    use crate::agent::Handle;
    use crate::attach::Lease;
    use demi_protocol::daemon::StopMode;

    let (_tmp, d) = scratch_daemon();
    let target = draft(&d);
    let id = &target.id;
    let admitted = || {
        d.owner_row(&d.reg.require_agent(id).unwrap())
            .unwrap()
            .attachment_writer
            .is_some()
    };
    let active = begin(&d, &target, &["during-stop"]);
    d.reg.set_stop_intent(id, Some(StopMode::Park)).unwrap();
    assert!(!admitted());
    assert!(Hub::write(&d, chunk(&active, 0, b"stop")).is_err());
    d.reg.set_stop_intent(id, None).unwrap();
    assert!(Hub::commit(&d, active).is_err());

    let active = begin(&d, &target, &["during-restart"]);
    d.reg
        .set_launch_exit(id, 1, &serde_json::json!({}))
        .unwrap();
    assert!(!admitted());
    d.reg.insert_launch(id, 2).unwrap();
    assert!(admitted());
    assert!(
        Hub::commit(&d, active).is_err(),
        "do not finish another writer's transfer"
    );

    let active = begin(&d, &target, &["during-attach"]);
    let record = d.reg.require_agent(id).unwrap();
    d.reg
        .save_lease(id, &Lease::new(&d.cfg, &record, false))
        .unwrap();
    assert!(!admitted());
    assert!(Hub::commit(&d, active).is_err());

    let other = AgentId(ulid());
    let mut worker = record.clone();
    worker.id = other.clone();
    worker.name = other.0.clone();
    d.reg.insert_agent(&worker).unwrap();
    let unknown = AttachmentDraft {
        id: other.clone(),
        ..target
    };
    assert!(admit(&d, &unknown, 1, 0).is_err());
    install_handle(&d, other.clone(), Handle::stub_live_writer().0);
    assert!(admit(&d, &unknown, 1, 0).is_err(), "no durable launch");
    d.reg.insert_launch(&other, 1).unwrap();
    assert!(admit(&d, &unknown, 1, 0).is_ok());
}

#[test]
fn only_live_director_roots_offer_general_imports_without_a_project_fence() {
    use crate::attach::Lease;
    use demi_protocol::authority::AuthorityFence;

    let (_tmp, d) = scratch_daemon();
    let root = live_draft(&d, director_record(AgentId(ulid())));
    let rec = d.reg.require_agent(&root.id).unwrap();
    assert_eq!(d.owner_row(&rec).unwrap().attachment_writer, Some(1));
    let mut forged = root.clone();
    forged.authority = Some(AuthorityFence {
        lead_id: root.id.clone(),
        revision: 0,
    });
    assert!(admit(&d, &forged, 1, 0).is_err());

    let mut nested = director_record(AgentId(ulid()));
    nested.parent_id = Some(root.id.clone());
    nested.depth = 1;
    let nested = live_draft(&d, nested);
    let child = d.reg.require_agent(&nested.id).unwrap();
    assert_eq!(d.owner_row(&child).unwrap().attachment_writer, None);
    assert!(admit(&d, &nested, 1, 0).is_err());

    let active = begin(&d, &root, &["copying"]);
    d.reg
        .save_lease(&root.id, &Lease::new(&d.cfg, &rec, false))
        .unwrap();
    assert_eq!(d.owner_row(&rec).unwrap().attachment_writer, None);
    assert!(Hub::commit(&d, active).is_err());
    assert!(admit(&d, &root, 1, 0).is_err());
}

#[test]
fn rotation_during_commit_revokes_only_the_stale_copy_before_returning_refs() {
    let (_tmp, d) = scratch_daemon();
    let draft = live_draft(&d, director_record(AgentId(ulid())));
    let keep = begin(&d, &draft, &["keep"]);
    Hub::write(&d, chunk(&keep, 0, b"old draft")).unwrap();
    let refs = Hub::commit(&d, keep.clone()).unwrap();
    let stale = begin(&d, &draft, &["copying"]);
    Hub::write(&d, chunk(&stale, 0, b"stale")).unwrap();
    // Interleave a whole rotation with the blocking commit, before the
    // daemon can expose the new references to another caller.
    let result = Hub::stage(&d, &stale.import_id, |s| {
        let refs = s.commit(&d.cfg.paths, &stale.import_id)?;
        rotate_stub_director(&d, &draft.id);
        Ok(refs)
    });
    assert!(result.unwrap_err().contains("conversation changed"));
    assert!(!leaf(&d, &draft).join(&stale.import_id).exists());

    let stale = begin(&d, &draft, &["writing"]);
    rotate_stub_director(&d, &draft.id);
    assert!(Hub::write(&d, chunk(&stale, 0, b"late")).is_err());
    assert!(!leaf(&d, &draft).join(&stale.import_id).exists());

    // Even an abandoned import cannot block the new writer's first copy.
    let stale = begin(&d, &draft, &["abandoned"]);
    rotate_stub_director(&d, &draft.id);
    let fresh = begin(&d, &draft, &["new"]);
    assert!(!leaf(&d, &draft).join(&stale.import_id).exists());
    assert!(Hub::commit(&d, stale).is_err());
    let new_refs = Hub::commit(&d, fresh.clone()).unwrap();
    let request = AttachmentSendParams {
        draft: draft.clone(),
        writer_launch: 4,
        conversation_generation: 3,
        text: String::new(),
        attachments: vec![refs[0].id.clone(), new_refs[0].id.clone()],
    };
    let prompt = Hub::prompt(&d, &request).unwrap();
    assert!(prompt.contains(&keep.import_id) && prompt.contains(&fresh.import_id));
    assert_eq!(
        d.attachments
            .store
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .index
            .workers[&draft.id]
            .usage(),
        (9, 2)
    );
}

#[tokio::test]
async fn remove_cleans_only_the_peer_director_and_recreate_never_retargets_refs() {
    use demi_protocol::history::RemoveWorkspace;

    let (tmp, d) = scratch_daemon();
    let primary = live_draft(&d, director_record(AgentId(ulid())));
    assert_eq!(d.reg.primary_director().unwrap().unwrap().id, primary.id);
    let peer = live_draft(&d, director_record(AgentId(ulid())));
    let primary_batch = begin(&d, &primary, &["primary"]);
    let refs = Hub::commit(&d, primary_batch.clone()).unwrap();
    let peer_batch = begin(&d, &peer, &["peer"]);
    Hub::commit(&d, peer_batch).unwrap();

    let mut request = AttachmentSendParams {
        draft: peer.clone(),
        writer_launch: 1,
        conversation_generation: 0,
        text: String::new(),
        attachments: vec![refs[0].id.clone()],
    };
    assert!(Hub::prompt(&d, &request).is_err());
    for id in [&primary.id, &peer.id] {
        d.reg
            .set_lifecycle(id, &Lifecycle::Parked { auto: None })
            .unwrap();
    }
    assert!(d.remove(&primary.id, RemoveWorkspace::Keep).await.is_err());
    assert!(leaf(&d, &primary).join(&primary_batch.import_id).exists());

    let replacement = director_record(AgentId(ulid()));
    d.reg
        .replace_director(&primary.id, &replacement, None, None)
        .unwrap();
    d.reg.insert_launch(&primary.id, 2).unwrap();
    d.reg
        .set_lifecycle(&primary.id, &Lifecycle::Running)
        .unwrap();
    request.draft = primary.clone();
    request.writer_launch = 2;
    // The old director can be resumed as a worker under the exact same ID,
    // but that role cannot claim or reuse the director's draft.
    assert!(admit(&d, &primary, 2, 0).is_ok());
    assert!(Hub::prompt(&d, &request).is_err());
    assert!(Hub::claim(&d, &request).is_err());
    drop(d);

    let d = daemon(tmp.path());
    d.remove(&peer.id, RemoveWorkspace::Keep).await.unwrap();
    assert!(!leaf(&d, &peer).exists());
    assert!(leaf(&d, &primary).join(primary_batch.import_id).exists());
}

#[test]
fn cancellation_bad_chunk_and_expiry_remove_staging_without_publishing() {
    let (_tmp, d) = scratch_daemon();
    let draft = draft(&d);
    let a = begin(&d, &draft, &["one", "two"]);
    Hub::write(&d, chunk(&a, 0, b"first staged file")).unwrap();
    assert!(Hub::write(&d, chunk(&a, 2, b"unknown file")).is_err());
    assert!(!leaf(&d, &draft).join(&a.import_id).exists());
    assert!(Hub::commit(&d, a).is_err());
    let b = begin(&d, &draft, &["cancel"]);
    Hub::cancel(&d, b.clone()).unwrap();
    assert!(!leaf(&d, &draft).join(&b.import_id).exists());
    assert!(Hub::write(&d, chunk(&b, 0, b"late bytes")).is_err());
    let c = begin(&d, &draft, &["expire"]);
    d.attachments
        .store
        .lock()
        .unwrap()
        .as_mut()
        .unwrap()
        .pending
        .get_mut(&c.import_id)
        .unwrap()
        .started = Instant::now() - DEADLINE;
    d.attachments.sweep(&d);
    assert!(!leaf(&d, &draft).join(&c.import_id).exists());
    assert!(Hub::commit(&d, c).is_err());
}

#[test]
fn late_cancel_revokes_committed_refs_and_reclaims_only_the_exact_charge() {
    let (_tmp, d) = scratch_daemon();
    let draft = draft(&d);
    let first = begin(&d, &draft, &["keep"]);
    Hub::write(&d, chunk(&first, 0, b"keep")).unwrap();
    let keep = Hub::commit(&d, first.clone()).unwrap();
    let second = begin(&d, &draft, &["cancel"]);
    Hub::write(&d, chunk(&second, 0, b"cancel")).unwrap();
    let cancel = Hub::commit(&d, second.clone()).unwrap();
    let usage = || {
        d.attachments
            .store
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .index
            .workers[&draft.id]
            .usage()
    };
    assert_eq!(usage(), (10, 2));
    let send = AttachmentSendParams {
        writer_launch: 1,
        conversation_generation: 0,
        draft: draft.clone(),
        text: "read both".into(),
        attachments: vec![keep[0].id.clone(), cancel[0].id.clone()],
    };
    // The actor was able to prepare text before the copy worker learned its
    // Commit result was stale. Cancel wins if the actor hasn't claimed yet.
    assert!(Hub::prompt(&d, &send).is_ok());
    Hub::cancel(&d, second.clone()).unwrap();
    Hub::cancel(&d, second.clone()).unwrap();
    assert_eq!(usage(), (4, 1));
    assert!(!leaf(&d, &draft).join(second.import_id).exists());
    assert!(leaf(&d, &draft).join(&first.import_id).exists());
    assert!(Hub::claim(&d, &send).is_err());
    assert!(Hub::prompt(&d, &send).is_err());
    // A failed multi-batch claim doesn't pin the valid prefix either.
    Hub::cancel(&d, first).unwrap();
    assert_eq!(usage(), (0, 0));
}

#[test]
fn cancel_committed_batch_refuses_substitution() {
    let (tmp, d) = scratch_daemon();
    let draft = draft(&d);
    let batch = begin(&d, &draft, &["report"]);
    Hub::write(&d, chunk(&batch, 0, b"test")).unwrap();
    Hub::commit(&d, batch.clone()).unwrap();
    let dir = leaf(&d, &draft).join(&batch.import_id);
    let saved = tmp.path().join("saved batch");
    std::fs::rename(&dir, &saved).unwrap();
    symlink(&saved, &dir).unwrap();
    assert!(Hub::cancel(&d, batch.clone()).is_err());
    assert_eq!(std::fs::read(saved.join("file-0")).unwrap(), b"test");
    std::fs::remove_file(&dir).unwrap();
    std::fs::rename(&saved, &dir).unwrap();
    Hub::cancel(&d, batch).unwrap();
    assert!(!dir.exists());
}

#[test]
fn unsafe_staging_leaf_keeps_its_durable_slot_across_restart() {
    let (tmp, d) = scratch_daemon();
    let first = draft(&d);
    let batch = begin(&d, &first, &["example"]);
    let original = leaf(&d, &first).join(&batch.import_id);
    let saved = tmp.path().join("saved");
    std::fs::rename(&original, &saved).unwrap();
    symlink(&saved, &original).unwrap();
    assert!(Hub::cancel(&d, batch).is_err());
    for _ in 1..MAX_PENDING {
        begin(&d, &draft(&d), &["example"]);
    }
    let next = AttachmentBeginParams {
        writer_launch: 1,
        conversation_generation: 0,
        draft: draft(&d),
        files: vec![AttachmentFile {
            name: "overflow".into(),
        }],
    };
    assert!(Hub::begin(&d, next).is_err());
    let paths = d.cfg.paths.clone();
    drop(d);
    assert!(Store::open(&paths, false).unwrap().is_some());
    assert!(original.is_symlink());
}

#[test]
fn enforce_concurrent_and_actual_byte_limits() {
    let (_tmp, d) = scratch_daemon();
    let ids: Vec<_> = (0..=MAX_PENDING).map(|_| draft(&d)).collect();
    let jobs: Vec<_> = ids[..MAX_PENDING]
        .iter()
        .map(|id| begin(&d, id, &["test"]))
        .collect();
    let begin_params = |draft: &AttachmentDraft| AttachmentBeginParams {
        writer_launch: 1,
        conversation_generation: 0,
        draft: draft.clone(),
        files: vec![AttachmentFile {
            name: "test".into(),
        }],
    };
    assert!(Hub::begin(&d, begin_params(&ids[MAX_PENDING])).is_err());
    assert!(Hub::begin(&d, begin_params(&ids[0])).is_err());
    // A test reservation of three bytes isolates the quota check from the
    // transfer limit. Three decoded bytes fit, even though base64 uses four.
    let paths = &d.cfg.paths;
    d.attachments
        .store
        .lock()
        .unwrap()
        .as_mut()
        .unwrap()
        .update(paths, |index| {
            index
                .workers
                .get_mut(&ids[0].id)
                .unwrap()
                .pending
                .as_mut()
                .unwrap()
                .1
                .bytes = 3;
        })
        .unwrap();
    Hub::write(&d, chunk(&jobs[0], 0, b"abc")).unwrap();
    assert!(Hub::write(&d, chunk(&jobs[0], 0, b"d")).is_err());
    assert!(!leaf(&d, &ids[0]).join(&jobs[0].import_id).exists());
    let job = begin(&d, &ids[MAX_PENDING], &["oversized"]);
    assert!(Hub::write(&d, chunk(&job, 0, &vec![0; MAX_CHUNK_BYTES + 1])).is_err());
    assert!(Hub::commit(&d, job).is_err());
}

#[test]
fn reject_symlink_substitution_and_do_not_remove_unproved_leaf() {
    let (tmp, d) = scratch_daemon();
    let draft = draft(&d);
    let job = begin(&d, &draft, &["file.txt"]);
    let target = tmp.path().join("outside");
    std::fs::write(&target, b"unchanged").unwrap();
    let file = leaf(&d, &draft).join(&job.import_id).join("file-0.txt");
    std::fs::remove_file(&file).unwrap();
    symlink(&target, &file).unwrap();
    assert!(Hub::write(&d, chunk(&job, 0, b"not written")).is_err());
    assert_eq!(std::fs::read(&target).unwrap(), b"unchanged");
    assert!(!leaf(&d, &draft).join(&job.import_id).exists());

    let saved = tmp.path().join("saved");
    std::fs::rename(leaf(&d, &draft), &saved).unwrap();
    symlink(&saved, leaf(&d, &draft)).unwrap();
    assert!(Hub::remove(&d, &draft.id).is_err());
    assert!(saved.join(witness::NAME).exists());
}

#[test]
fn a_new_import_replaces_only_an_absent_namespace_and_expires_old_refs() {
    let (tmp, d) = scratch_daemon();
    let one = draft(&d);
    let other = draft(&d);
    let batch = begin(&d, &one, &["old"]);
    Hub::write(&d, chunk(&batch, 0, b"old")).unwrap();
    let refs = Hub::commit(&d, batch.clone()).unwrap();
    let pending = begin(&d, &other, &["pending"]);
    let root = d.cfg.paths.cache.join(NAMESPACE);
    let evicted = tmp.path().join("removed-cache");
    std::fs::rename(&root, &evicted).unwrap();

    // The old reservation must not prevent the owner importing again.
    let fresh = begin(&d, &other, &["fresh"]);
    assert!(Hub::write(&d, chunk(&pending, 0, b"late")).is_err());
    assert!(Hub::commit(&d, pending).is_err());
    let stale = AttachmentSendParams {
        writer_launch: 1,
        conversation_generation: 0,
        draft: one.clone(),
        text: "stale".into(),
        attachments: vec![refs[0].id.clone()],
    };
    assert!(Hub::prompt(&d, &stale).is_err());
    assert!(Hub::claim(&d, &stale).is_err());
    Hub::write(&d, chunk(&fresh, 0, b"new")).unwrap();
    Hub::commit(&d, fresh.clone()).unwrap();
    Hub::cancel(&d, batch.clone()).unwrap();
    assert!(leaf(&d, &other).join(fresh.import_id).exists());
    assert!(evicted.join(&one.id.0).join(batch.import_id).exists());
    let reopened = Store::open(&d.cfg.paths, false).unwrap().unwrap();
    assert_eq!(reopened.index.workers.len(), 1);
    assert_eq!(reopened.index.workers[&other.id].usage(), (3, 1));
}

#[tokio::test]
async fn keep_after_cache_eviction_survives_restart_without_recreating_the_namespace() {
    use demi_protocol::history::RemoveWorkspace;

    let (tmp, d) = scratch_daemon();
    let one = draft(&d);
    let batch = begin(&d, &one, &["old"]);
    Hub::commit(&d, batch).unwrap();
    d.reg
        .set_lifecycle(&one.id, &Lifecycle::Parked { auto: None })
        .unwrap();
    let cache = d.cfg.paths.cache.clone();
    drop(d);
    std::fs::rename(&cache, tmp.path().join("removed-cache")).unwrap();

    let d = daemon(tmp.path());
    d.remove(&one.id, RemoveWorkspace::Keep).await.unwrap();
    assert!(d.reg.require_agent(&one.id).is_err());
    assert!(!cache.join(NAMESPACE).exists());
    let two = draft(&d);
    let fresh = begin(&d, &two, &["new"]);
    Hub::commit(&d, fresh).unwrap();
}

#[test]
fn replacement_or_changed_receipt_never_counts_as_eviction() {
    let (tmp, d) = scratch_daemon();
    let one = draft(&d);
    let batch = begin(&d, &one, &["old"]);
    Hub::commit(&d, batch).unwrap();
    let root = d.cfg.paths.cache.join(NAMESPACE);
    let old = tmp.path().join("removed-cache");
    std::fs::rename(&root, &old).unwrap();
    let attempt = || {
        Hub::begin(
            &d,
            AttachmentBeginParams {
                draft: one.clone(),
                writer_launch: 1,
                conversation_generation: 0,
                files: vec![AttachmentFile { name: "new".into() }],
            },
        )
    };
    symlink(&old, &root).unwrap();
    assert!(attempt().is_err());
    assert!(Hub::remove(&d, &one.id).is_err());
    std::fs::remove_file(&root).unwrap();
    std::fs::create_dir(&root).unwrap();
    let unowned = root.join("unowned");
    std::fs::write(&unowned, b"leave me").unwrap();
    assert!(attempt().is_err());
    assert!(Hub::remove(&d, &one.id).is_err());
    assert_eq!(std::fs::read(&unowned).unwrap(), b"leave me");
    std::fs::rename(&root, tmp.path().join("replacement")).unwrap();
    std::fs::remove_file(d.cfg.paths.state.join(NAMESPACE).join(INDEX)).unwrap();
    assert!(attempt().is_err());
    assert!(Hub::remove(&d, &one.id).is_err());
    assert!(!root.exists());
}

#[tokio::test]
async fn restart_expires_refs_but_keep_removes_exact_worker_cache() {
    use demi_protocol::history::RemoveWorkspace;

    let (tmp, d) = scratch_daemon();
    let one = draft(&d);
    let other = draft(&d);
    let base = d.cfg.paths.cache.join(NAMESPACE);
    let job = begin(&d, &one, &["file.txt"]);
    Hub::write(&d, chunk(&job, 0, b"retained bytes")).unwrap();
    let committed = Hub::commit(&d, job.clone()).unwrap();
    let pending = begin(&d, &one, &["pending.png"]);
    Hub::write(&d, chunk(&pending, 0, b"partial")).unwrap();
    let neighbor = begin(&d, &other, &["neighbor"]);
    Hub::commit(&d, neighbor.clone()).unwrap();
    d.reg
        .set_lifecycle(&one.id, &Lifecycle::Parked { auto: None })
        .unwrap();
    drop(d);

    let d = daemon(tmp.path());
    let store = Store::open(&d.cfg.paths, false).unwrap().unwrap();
    assert_eq!(store.index.workers[&one.id].usage(), (14, 1));
    assert!(base.join(&one.id.0).join(&job.import_id).exists());
    assert!(!base.join(&one.id.0).join(pending.import_id).exists());
    let attempt = AttachmentSendParams {
        writer_launch: 1,
        conversation_generation: 0,
        draft: one.clone(),
        text: "cannot replay".into(),
        attachments: vec![committed[0].id.clone()],
    };
    assert!(Hub::prompt(&d, &attempt).is_err());
    Hub::cancel(&d, job.clone()).unwrap();
    assert!(base.join(&one.id.0).join(&job.import_id).exists());

    d.remove(&one.id, RemoveWorkspace::Keep).await.unwrap();
    assert!(!base.join(&one.id.0).exists());
    assert!(base.join(&other.id.0).join(neighbor.import_id).exists());
    assert!(d.reg.require_agent(&one.id).is_err());
}
