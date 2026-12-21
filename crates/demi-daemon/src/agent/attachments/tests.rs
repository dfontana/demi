use super::*;
use crate::admission::Prompt;
use crate::agent::Handle;
use crate::agent::connected_actor::ConnectedActor;
use crate::daemon::test_support::install_handle;
use crate::util::ulid;
use demi_adapters::driver::ControlResponse;
use demi_protocol::attachment::{AttachmentBeginParams, AttachmentDraft, AttachmentFile};
use demi_protocol::daemon::SendMode;

#[tokio::test]
async fn attachment_send_never_drains_held_input_or_queues_a_busy_prompt() {
    let mut w = ConnectedActor::new(&ulid());
    install_handle(&w.actor.d, w.actor.id.clone(), Handle::stub_live_writer().0);
    let draft = AttachmentDraft {
        id: w.actor.id.clone(),
        draft_id: ulid(),
        authority: None,
        cache_generation: w.actor.d.attachments.generation.clone(),
    };
    let batch = Hub::begin(
        &w.actor.d,
        AttachmentBeginParams {
            writer_launch: 1,
            conversation_generation: 0,
            draft: draft.clone(),
            files: vec![AttachmentFile {
                name: "report.txt".into(),
            }],
        },
    )
    .unwrap();
    let refs = Hub::commit(&w.actor.d, batch.clone()).unwrap();
    let request = AttachmentSendParams {
        writer_launch: 1,
        conversation_generation: 0,
        draft,
        text: String::new(),
        attachments: vec![refs[0].id.clone()],
    };
    let mut stale = request.clone();
    stale.writer_launch += 1;
    let (reply, result) = oneshot::channel();
    w.actor.send_attachments(stale, reply).await;
    assert!(
        matches!(result.await.unwrap(), Err(AttachmentSendError::Refused(e)) if e.contains("writer changed"))
    );
    assert!(w.encoded.lock().unwrap().is_empty());

    w.actor.status = RunStatus::Thinking;
    let (reply, result) = oneshot::channel();
    w.actor.send_attachments(request.clone(), reply).await;
    assert!(
        matches!(result.await.unwrap(), Err(AttachmentSendError::Refused(e)) if e.contains("idle"))
    );
    assert!(w.encoded.lock().unwrap().is_empty());

    w.actor.status = RunStatus::Idle;
    use demi_protocol::event::{AgentEvent, QueuedMessage};
    w.actor.d.reg.apply_live_event(
        &w.actor.id,
        &AgentEvent::Queue(vec![QueuedMessage {
            text: "prior owner steering".into(),
            follow_up: false,
            origin: Some(Origin::Human),
        }]),
    );
    let (reply, result) = oneshot::channel();
    w.actor.send_attachments(request.clone(), reply).await;
    assert!(
        matches!(result.await.unwrap(), Err(AttachmentSendError::Refused(e)) if e.contains("queued"))
    );
    assert!(w.actor.d.reg.owner_steer_queued(&w.actor.id));
    assert!(w.encoded.lock().unwrap().is_empty());
    w.actor
        .d
        .reg
        .apply_live_event(&w.actor.id, &AgentEvent::Queue(vec![]));

    let held = vec![Prompt {
        files: None,
        text: "held".into(),
        mode: SendMode::Auto,
        origin: Origin::Human,
    }];
    w.actor.d.reg.set_held_prompts(&w.actor.id, &held).unwrap();
    let (reply, result) = oneshot::channel();
    w.actor.send_attachments(request.clone(), reply).await;
    assert!(
        matches!(result.await.unwrap(), Err(AttachmentSendError::Refused(e)) if e.contains("held"))
    );
    assert_eq!(
        w.actor.d.reg.held_prompts(&w.actor.id).unwrap()[0].text,
        "held"
    );
    assert!(w.encoded.lock().unwrap().is_empty());

    w.actor.d.reg.set_held_prompts(&w.actor.id, &[]).unwrap();
    let (reply, result) = oneshot::channel();
    w.actor.send_attachments(request.clone(), reply).await;
    // The actor has claimed the batch, but the writer has not received the
    // journaled input or answered yet. A late cancel is harmless now.
    Hub::cancel(&w.actor.d, batch.clone()).unwrap();
    assert!(Hub::prompt(&w.actor.d, &request).is_ok());
    assert!(
        matches!(w.encoded.lock().unwrap().as_slice(), [HarnessCommand::SendIdle { text, origin: Origin::Human, attachment_prompt_excerpt }] if text.starts_with("Attached files") && text.contains("file-0.txt") && attachment_prompt_excerpt == "Attached files")
    );
    let id = w.actor.receipts.controls.keys().next().unwrap().clone();
    w.stdin_write().await;
    w.actor
        .control_response(
            id,
            Ok(ControlResponse::Prompt {
                handled: false,
                started: true,
            }),
        )
        .await;
    assert_eq!(result.await.unwrap().unwrap(), Disposition::Sent);
    Hub::cancel(&w.actor.d, batch).unwrap();
    assert!(
        Hub::prompt(&w.actor.d, &request)
            .unwrap_err()
            .contains("already sent")
    );
}

#[tokio::test]
async fn an_attachment_cannot_bypass_a_late_decision_or_follow_a_new_audience() {
    use crate::attachments::admit;
    use crate::daemon::test_support::{director_record, question, record};
    use crate::registry::Transfer;
    use demi_protocol::authority::{AuthorityFence, HandbackQuietParams, TakeParams};

    let director = director_record("director".into());
    let mut lead = record(demi_protocol::ids::AgentId(ulid()));
    lead.parent_id = Some(director.id.clone());
    lead.spec.parent_id.clone_from(&lead.parent_id);
    let mut w = ConnectedActor::for_agent(lead);
    let d = w.actor.d.clone();
    let id = w.actor.id.clone();
    d.reg.insert_agent(&director).unwrap();
    install_handle(&d, id.clone(), Handle::stub_live_writer().0);
    let draft = |revision| AttachmentDraft {
        id: id.clone(),
        draft_id: ulid(),
        authority: Some(AuthorityFence {
            lead_id: id.clone(),
            revision,
        }),
        cache_generation: d.attachments.generation.clone(),
    };
    let stage = |draft| {
        Hub::begin(
            &d,
            AttachmentBeginParams {
                writer_launch: 1,
                conversation_generation: 0,
                draft,
                files: vec![AttachmentFile {
                    name: "notes".into(),
                }],
            },
        )
    };
    let mut request = AttachmentSendParams {
        writer_launch: 1,
        conversation_generation: 0,
        draft: draft(0),
        text: "read these notes".into(),
        attachments: vec![],
    };
    let batch = stage(request.draft.clone()).unwrap();
    request
        .attachments
        .push(Hub::commit(&d, batch.clone()).unwrap()[0].id.clone());
    let socket_admission = admit(&d, &request.draft, 1, 0).unwrap();
    // An exact delegated question can open after socket admission and
    // remain pending even while another owner client is answering it.
    let decision = question("late", &id, 1);
    d.reg.open_request(&decision, 1).unwrap();
    for answering in [false, true] {
        if answering {
            assert!(d.reg.claim_request_answer(&decision.id).unwrap());
        }
        let (reply, result) = oneshot::channel();
        w.actor.send_attachments(request.clone(), reply).await;
        assert!(
            matches!(result.await.unwrap(), Err(AttachmentSendError::Refused(e)) if e.contains("decision"))
        );
        assert!(Hub::claim(&d, &request).is_err());
    }
    drop(socket_admission);
    d.reg.finish_request_answer(&decision.id, true).unwrap();
    let pending = stage(request.draft.clone()).unwrap();
    let take = d
        .reg
        .coordination
        .transfer(
            &d,
            Transfer::TakeQuiet(&TakeParams {
                director_id: director.id.clone(),
                lead_id: id.clone(),
                expected_revision: 0,
                operation_id: ulid(),
                expected_open_request_id: None,
            }),
        )
        .await
        .unwrap();
    assert_eq!(take.authority.revision, 1);
    assert!(Hub::commit(&d, pending).is_err());
    let (reply, result) = oneshot::channel();
    w.actor.send_attachments(request.clone(), reply).await;
    assert!(
        matches!(result.await.unwrap(), Err(AttachmentSendError::Refused(e)) if e.contains("authority"))
    );
    // Updating only the fence cannot repurpose a copy made for a different audience.
    request.draft.authority = draft(1).authority;
    assert!(Hub::prompt(&d, &request).is_err());
    let handback = d
        .reg
        .coordination
        .transfer(
            &d,
            Transfer::HandbackLive(&HandbackQuietParams {
                director_id: director.id,
                lead_id: id.clone(),
                expected_revision: 1,
                operation_id: ulid(),
            }),
        )
        .await
        .unwrap();
    assert_eq!(handback.authority.revision, 2);
    assert!(d.reg.protected_work(&id).unwrap());
    assert!(stage(draft(2)).unwrap_err().contains("private run"));
    // Revocation remains possible even after transfer; no send claimed the copy.
    Hub::cancel(&d, batch).unwrap();
    request.draft.authority = draft(0).authority;
    assert!(Hub::prompt(&d, &request).is_err());
    assert!(w.encoded.lock().unwrap().is_empty());
    assert!(crate::journal::read_log(&w.journal, 0).unwrap().is_empty());
}

#[tokio::test]
async fn attachment_worker_result_reaches_its_lead_without_relaying_cache_paths() {
    use crate::daemon::test_support::record;
    use crate::journal::Dir;
    use crate::registry::RoutePlan;
    use demi_adapters::pi::PiCodec;
    use serde_json::{Value, json};

    for (original, expected) in [
        ("  review\n the file ", "review the file"),
        ("  ", "Attached files"),
    ] {
        let lead = record("lead".into());
        let mut worker = record(demi_protocol::ids::AgentId(ulid()));
        worker.parent_id = Some(lead.id.clone());
        worker.spec.parent_id = worker.parent_id.clone();
        let mut w = ConnectedActor::for_agent(worker);
        install_handle(&w.actor.d, w.actor.id.clone(), Handle::stub_live_writer().0);
        w.actor.d.reg.insert_agent(&lead).unwrap();
        w.actor.codec = Some(Box::new(PiCodec::new(
            w.actor.id.clone(),
            1,
            "test",
            "/unused",
        )));
        let draft = AttachmentDraft {
            id: w.actor.id.clone(),
            draft_id: ulid(),
            authority: None,
            cache_generation: w.actor.d.attachments.generation.clone(),
        };
        let batch = Hub::begin(
            &w.actor.d,
            AttachmentBeginParams {
                writer_launch: 1,
                conversation_generation: 0,
                draft: draft.clone(),
                files: vec![AttachmentFile {
                    name: "private-name.txt".into(),
                }],
            },
        )
        .unwrap();
        let refs = Hub::commit(&w.actor.d, batch.clone()).unwrap();
        let (reply, result) = oneshot::channel();
        w.actor
            .send_attachments(
                AttachmentSendParams {
                    writer_launch: 1,
                    conversation_generation: 0,
                    draft,
                    text: original.into(),
                    attachments: vec![refs[0].id.clone()],
                },
                reply,
            )
            .await;
        let frame: Value = serde_json::from_str(&w.stdin_write().await).unwrap();
        let projected = frame["message"].as_str().unwrap();
        assert!(projected.contains(&batch.import_id));
        assert_eq!(frame["_meta"]["demi"]["attachmentPromptExcerpt"], expected);

        let user = json!({"role":"user","content":projected,"_meta":{"demi":{"attachmentPromptExcerpt":"forged"}}});
        let answer = json!({"role":"assistant","content":"review complete"});
        for event in [
            json!({"type":"response","id":frame["id"],"command":"prompt","success":true,"data":{"disposition":"started"}}),
            json!({"type":"agent_start"}),
            json!({"type":"message_start","message":user}),
            json!({"type":"message_end","message":user}),
            json!({"type":"message_start","message":answer}),
            json!({"type":"message_end","message":answer}),
            json!({"type":"agent_settled"}),
        ] {
            w.actor
                .record_frame(Dir::Out, event.to_string().into_bytes())
                .await;
        }
        assert_eq!(result.await.unwrap().unwrap(), Disposition::Sent);
        let routes = w
            .actor
            .d
            .reg
            .pending_result_routes(RoutePlan::Push)
            .unwrap();
        assert_eq!(routes.len(), 1);
        assert_eq!(routes[0].parent.as_ref(), Some(&lead.id));
        let deliveries = w
            .actor
            .d
            .reg
            .load_pending_deliveries(std::slice::from_ref(&routes[0].id), Some(&lead.id))
            .unwrap();
        assert_eq!(deliveries[0].text, "review complete");
        assert_eq!(deliveries[0].owner_prompt.as_deref(), Some(expected));
        let relayed = demi_protocol::envelope::format_results(&deliveries);
        assert!(relayed.contains(&format!("prompted_by=\"owner\" prompt=\"{expected}\"")));
        assert!(!relayed.contains(&batch.import_id));
        assert!(!relayed.contains("file-0.txt"));
    }
}

#[tokio::test]
async fn general_attachments_follow_only_an_explicit_fresh_send_and_a_correlated_start() {
    use crate::agent::Cmd;
    use crate::attachments::admit;
    use crate::daemon::test_support::{director_record, rotate_stub_director};

    let root = director_record(demi_protocol::ids::AgentId(ulid()));
    let id = root.id.clone();
    let mut w = ConnectedActor::for_agent(root);
    let d = w.actor.d.clone();
    install_handle(&d, id.clone(), Handle::stub_live_writer().0);
    let mut begin = AttachmentBeginParams {
        draft: AttachmentDraft {
            id: id.clone(),
            draft_id: ulid(),
            authority: None,
            cache_generation: d.attachments.generation.clone(),
        },
        writer_launch: 1,
        conversation_generation: 0,
        files: vec![
            AttachmentFile { name: "one".into() },
            AttachmentFile { name: "two".into() },
        ],
    };
    // A stale owner row and live-looking handle cannot override a closing
    // actor pipe. A working but otherwise live writer can still stage.
    w.actor.rpc_live.store(false, Ordering::Relaxed);
    let (reply, result) = oneshot::channel();
    w.actor
        .command(Cmd::BeginAttachments {
            params: begin.clone(),
            reply,
        })
        .await;
    assert!(result.await.unwrap().is_err());
    w.actor.rpc_live.store(true, Ordering::Relaxed);
    w.actor.status = RunStatus::Thinking;
    let (reply, result) = oneshot::channel();
    w.actor
        .command(Cmd::BeginAttachments {
            params: begin.clone(),
            reply,
        })
        .await;
    let batch = result.await.unwrap().unwrap();
    w.actor.status = RunStatus::Idle;
    let refs = Hub::commit(&d, batch.clone()).unwrap();
    let mut send = AttachmentSendParams {
        draft: begin.draft.clone(),
        writer_launch: 1,
        conversation_generation: 0,
        text: "read the file".into(),
        attachments: vec![refs[0].id.clone()],
    };

    // The socket accepted these addresses before a different TUI's /new.
    let _admission = admit(&d, &send.draft, 1, 0).unwrap();
    rotate_stub_director(&d, &id);
    let row = d.owner_row(&w.actor.record().unwrap()).unwrap();
    assert_eq!(row.conversation.unwrap().generation, 1);
    assert_eq!(row.attachment_writer, Some(2));
    for (actor, writer, generation) in [
        (1, 2, 1), // stale actor, even though the registry would admit
        (2, 1, 0), // queued with both old witnesses
        (2, 2, 0), // launch alone was refreshed
        (2, 1, 1), // generation alone was refreshed
    ] {
        w.actor.launch = actor;
        begin.writer_launch = writer;
        begin.conversation_generation = generation;
        send.writer_launch = writer;
        send.conversation_generation = generation;
        let (reply, result) = oneshot::channel();
        w.actor
            .command(Cmd::BeginAttachments {
                params: begin.clone(),
                reply,
            })
            .await;
        assert!(result.await.unwrap().is_err());
        let (reply, result) = oneshot::channel();
        w.actor
            .command(Cmd::SendAttachments {
                params: send.clone(),
                reply,
            })
            .await;
        assert!(matches!(
            result.await.unwrap(),
            Err(AttachmentSendError::Refused(_))
        ));
    }
    assert!(w.encoded.lock().unwrap().is_empty());
    assert!(crate::journal::read_log(&w.journal, 0).unwrap().is_empty());

    send.writer_launch = 2;
    send.conversation_generation = 1;
    for (ordinal, started) in [(0, false), (1, true)] {
        // An unconfirmed prompt never replays itself. Only another explicit
        // attempt can use these refs, after inspecting the old conversation.
        assert_eq!(w.encoded.lock().unwrap().len(), ordinal);
        let (reply, result) = oneshot::channel();
        w.actor
            .command(Cmd::SendAttachments {
                params: send.clone(),
                reply,
            })
            .await;
        assert_eq!(w.encoded.lock().unwrap().len(), ordinal + 1);
        assert!(!w.actor.runtime().attach_idle_candidate());
        w.stdin_write().await;
        assert!(!w.actor.runtime().attach_idle_candidate());
        let request = format!("request-{ordinal}");
        w.actor.prompt_received(&request);
        w.actor
            .control_response(
                request,
                Ok(ControlResponse::Prompt {
                    handled: false,
                    started,
                }),
            )
            .await;
        if started {
            assert_eq!(result.await.unwrap().unwrap(), Disposition::Sent);
        } else {
            assert!(
                matches!(result.await.unwrap(), Err(AttachmentSendError::Unconfirmed(e)) if e.contains("did not confirm"))
            );
            assert!(Hub::prompt(&d, &send).is_ok());
        }
    }
    // Confirmed refs don't follow a later rotation. The rest of the same
    // batch remains both pinned on disk and usable by its unsent draft.
    Hub::cancel(&d, batch).unwrap();
    rotate_stub_director(&d, &id);
    w.actor.launch = 3;
    send.writer_launch = 3;
    send.conversation_generation = 2;
    let (reply, result) = oneshot::channel();
    w.actor
        .command(Cmd::SendAttachments {
            params: send.clone(),
            reply,
        })
        .await;
    assert!(
        matches!(result.await.unwrap(), Err(AttachmentSendError::Refused(e)) if e.contains("already sent"))
    );
    assert_eq!(w.encoded.lock().unwrap().len(), 2);
    send.attachments = vec![refs[1].id.clone()];
    assert!(Hub::prompt(&d, &send).unwrap().contains("file-1"));
}
