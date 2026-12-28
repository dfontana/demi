use super::*;
use crate::attachments::Hub;
use crate::daemon::test_support::{director_record, record};
use crate::util::ulid;
use demi_adapters::driver::ControlResponse;
use demi_protocol::attachment::{
    AttachmentDraft, AttachmentFile, AttachmentWriteParams, ProjectAttachmentBeginParams,
    ProjectAttachments,
};
use demi_protocol::authority::AuthorityFence;
use demi_protocol::project::{ProjectCreateParams, ProjectRecoverHeldParams};

// Exercise the actual cache, registry transaction and intent reader without
// launching Pi. NoReplay panics if a refused opening reaches the launcher.
pub(crate) fn queued(d: &Daemon, text: &str) -> (AgentId, LaunchIntent) {
    let director = director_record(AgentId(ulid()));
    d.reg.insert_agent(&director).unwrap();
    let draft = AttachmentDraft {
        id: director.id.clone(),
        draft_id: ulid(),
        cache_generation: d.attachments.generation.clone(),
        authority: None,
    };
    let batch = Hub::project_begin(
        d,
        ProjectAttachmentBeginParams {
            draft: draft.clone(),
            files: vec![AttachmentFile {
                name: "private.txt".into(),
            }],
        },
    )
    .unwrap();
    Hub::write(
        d,
        AttachmentWriteParams {
            import_id: batch.import_id.clone(),
            file: 0,
            data: "YWJj".into(),
        },
    )
    .unwrap();
    let files = ProjectAttachments {
        draft,
        attachments: vec![Hub::commit(d, batch).unwrap().remove(0).id],
    };
    let params = ProjectCreateParams {
        director_id: director.id.clone(),
        operation_id: ulid(),
        text: text.into(),
        files: Some(files.clone()),
        model: None,
        thinking: None,
        repository: None,
        mcp: None,
    };
    let (created, _) = Hub::create_project(d, &files, |files| {
        let mut rec = record(files.lead_id.clone());
        rec.parent_id = Some(director.id);
        rec.spec.parent_id.clone_from(&rec.parent_id);
        rec.lifecycle = Lifecycle::Queued;
        rec.run_status = RunStatus::Starting;
        let intent = LaunchIntent {
            prompt: Some(Prompt {
                text: text.into(),
                origin: Origin::Human,
                mode: SendMode::Auto,
                files: Some(Box::new(files)),
            }),
            followups: vec![],
        };
        d.reg
            .insert_lightweight_project(&params, &mut rec, &intent, None, None)
    })
    .unwrap();
    let (id, _, intent) = d.reg.queue().unwrap().pop().unwrap();
    assert_eq!(id, created.lead_id);
    (id, intent)
}

#[tokio::test]
async fn only_an_exact_file_opening_survives_admission_and_owner_revision_drift_is_refused() {
    let (_tmp, d) = scratch_daemon();
    let (id, intent) = queued(&d, PATH_OPENING);
    let opening = intent.prompt.as_ref().unwrap();
    assert!(d.reg.matches_opening(&id, &intent).unwrap());
    let stored = serde_json::to_value(opening).unwrap();
    assert!(serde_json::from_value::<String>(stored["text"].clone()).is_err());
    assert!(
        !stored
            .to_string()
            .contains(d.cfg.paths.cache.to_str().unwrap())
    );
    for change in [
        "caption",
        "refs",
        "root",
        "lead",
        "role",
        "mode",
        "text-only",
        "tail",
    ] {
        let mut altered = intent.clone();
        let p = altered.prompt.as_mut().unwrap();
        let f = p.files.as_mut().unwrap();
        match change {
            "caption" => p.text.push(' '),
            "refs" => f.files.attachments[0] = ulid(),
            "root" => f.files.draft.id = AgentId(ulid()),
            "lead" => f.lead_id = AgentId(ulid()),
            "role" => p.origin = Origin::Director,
            "mode" => p.mode = SendMode::FollowUp,
            "text-only" => {
                p.files = None;
                assert_eq!(
                    serde_json::to_value(p).unwrap(),
                    serde_json::json!({
                        "text":PATH_OPENING,"mode":"auto","origin":"human"
                    })
                );
            }
            _ => altered.followups.push(opening.clone()),
        }
        assert!(!d.reg.matches_opening(&id, &altered).unwrap(), "{change}");
    }
    let seq = d.reg.reserve_opening(&id, &intent).unwrap().unwrap();
    let mut actor = Actor::new(d.clone(), id.clone(), Arc::default());
    actor
        .check_opening_target(&actor.record().unwrap(), opening.files.as_ref().unwrap())
        .unwrap();
    rusqlite::Connection::open(d.cfg.paths.db())
        .unwrap()
        .execute(
            "UPDATE project_authority SET revision=3 WHERE lead_id=?1",
            [&id.0],
        )
        .unwrap();
    actor
        .command(Cmd::AdmittedOpening {
            seq,
            boundary: None,
        })
        .await;
    assert!(d.reg.latest_launch(&id).unwrap().is_none());
    assert!(d.reg.claim_opening(&id, seq).unwrap().is_none());
    assert_eq!(
        serde_json::to_value(&d.reg.held_prompts(&id).unwrap()[0]).unwrap(),
        stored
    );
}

#[test]
fn cancelled_opening_cannot_merge_live_and_recovery_is_text_only_even_after_a_lost_reply() {
    for caption in ["", PATH_OPENING] {
        let (_tmp, d) = scratch_daemon();
        let (id, intent) = queued(&d, caption);
        let seq = d.reg.reserve_opening(&id, &intent).unwrap().unwrap();
        assert!(d.cancel_queued(&id, StopMode::Park).unwrap());
        assert!(d.reg.claim_opening(&id, seq).unwrap().is_none());
        assert!(d.take_held_prompts(&id).is_err());
        let mut resumed = LaunchIntent::default();
        resumed.merge_held(d.reg.held_prompts(&id).unwrap());
        assert!(d.reg.matches_opening(&id, &resumed).unwrap());
        let params = ProjectRecoverHeldParams {
            id: id.clone(),
            authority: AuthorityFence {
                lead_id: id.clone(),
                revision: 1,
            },
            expected_held_recovery: d.reg.held_batch_token(&id).unwrap().unwrap(),
        };
        let receipt = d.recover_held(&id, params.clone()).unwrap();
        assert_eq!(
            receipt.cleared,
            if caption.is_empty() {
                vec![]
            } else {
                vec![caption]
            }
        );
        assert!(
            receipt
                .held_queue_warning
                .as_ref()
                .unwrap()
                .contains("Re-attach")
        );
        assert!(d.reg.held_prompts(&id).unwrap().is_empty());
        assert!(d.recover_held(&id, params.clone()).is_err());
        assert_eq!(d.reg.held_recovery_status(&params).unwrap(), Some(receipt));
    }
}

#[test]
fn crash_during_file_probe_keeps_unwritten_input_but_never_requeues_it() {
    for caption in ["", "Private caption"] {
        let (_tmp, d) = scratch_daemon();
        let (id, mut intent) = queued(&d, caption);
        let followup = Prompt {
            text: "Later".into(),
            origin: Origin::Human,
            mode: SendMode::Auto,
            files: None,
        };
        intent.followups.push(followup.clone());
        assert!(d.reg.set_queued_intent(&id, &intent, false).unwrap());
        let seq = d.reg.reserve_opening(&id, &intent).unwrap().unwrap();
        d.reg.claim_opening(&id, seq).unwrap().unwrap();
        assert!(d.reg.queue().unwrap().is_empty());
        assert!(d.reg.claim_opening(&id, seq).unwrap().is_none());
        let first = d.reg.held_batch_token(&id).unwrap().unwrap();
        let expect: Vec<_> = intent
            .prompt
            .iter()
            .chain(&intent.followups)
            .cloned()
            .collect();
        assert_eq!(d.reg.held_prompts(&id).unwrap(), expect);
        assert!(
            d.owner_row(&d.reg.require_agent(&id).unwrap())
                .unwrap()
                .held_recovery
                .is_none()
        );

        // An explicit immediate retry keeps the exact input across its
        // own startup probe, invalidating any previous recovery offer.
        d.reg.schedule(&id, None, None, true).unwrap();
        assert_ne!(d.reg.held_batch_token(&id).unwrap().unwrap(), first);
        let mut altered = intent.clone();
        altered.followups.push(followup);
        assert!(d.reg.take_file_opening(&id, &altered).is_err());
        assert_eq!(d.reg.held_prompts(&id).unwrap(), expect);
        d.reg.take_file_opening(&id, &intent).unwrap();
        assert!(d.reg.take_file_opening(&id, &intent).is_err());
        assert!(d.reg.held_prompts(&id).unwrap().is_empty());
        assert!(d.reg.queue().unwrap().is_empty());
    }
}

#[tokio::test]
async fn only_correlated_start_releases_tail_and_only_unjournaled_opening_is_held() {
    for phase in ["staged", "lost reply", "handled", "started"] {
        let mut world = ConnectedActor::new("unused");
        let actor = &mut world.actor;
        let (id, mut intent) = queued(&actor.d, "");
        let seq = actor.d.reg.reserve_opening(&id, &intent).unwrap().unwrap();
        actor.d.reg.claim_opening(&id, seq).unwrap().unwrap();
        actor.d.reg.take_file_opening(&id, &intent).unwrap();
        actor.id = id.clone();
        let files = intent.prompt.as_ref().unwrap().files.clone().unwrap();
        let rendered = Hub::project_prompt(&actor.d, &files, "").unwrap();
        intent.followups.push(Prompt {
            text: "second".into(),
            files: None,
            origin: Origin::Human,
            mode: SendMode::FollowUp,
        });
        actor.stage_project_opening(intent, Some(rendered.clone()));
        assert!(
            matches!(world.encoded.lock().unwrap().first(), Some(HarnessCommand::SendIdle {
            origin: Origin::Human, text, attachment_prompt_excerpt,
        }) if text == &rendered && attachment_prompt_excerpt == "Attached files")
        );
        if phase != "staged" {
            actor.pump_staged_input();
            let reply = |started| {
                Ok(ControlResponse::Prompt {
                    started,
                    handled: !started,
                })
            };
            actor
                .control_response("unrelated".into(), reply(true))
                .await;
            actor.release_staged_barrier_if_done();
            actor.pump_staged_input();
            assert_eq!(
                crate::journal::read_log(&world.journal, 0).unwrap().len(),
                1
            );
            if phase != "lost reply" {
                actor
                    .control_response("request-0".into(), reply(phase == "started"))
                    .await;
                actor.release_staged_barrier_if_done();
                actor.pump_staged_input();
                assert_eq!(actor.transport_error.is_some(), phase == "handled");
            }
        }
        actor.abort_input("writer closed");
        actor.abort_input("again");
        let held = actor.d.reg.held_prompts(&id).unwrap();
        if phase == "started" {
            assert!(held.is_empty());
            assert_eq!(
                crate::journal::read_log(&world.journal, 0).unwrap().len(),
                2
            );
        } else {
            assert_eq!(held.len(), if phase == "staged" { 2 } else { 1 });
            assert_eq!(held.last().unwrap().text, "second");
            assert_eq!(
                held[0].files.as_ref(),
                (phase == "staged").then_some(&files)
            );
        }
    }
}
