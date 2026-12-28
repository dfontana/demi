use super::connected_actor::ConnectedActor;
use super::*;
use crate::daemon::test_support::{install_handle, lightweight_opening, scratch_daemon};

pub(super) mod files;

const PATH_OPENING: &str = "  /tmp/example file\n\n  Plan with me.  ";

#[tokio::test]
async fn stop_ahead_of_promotion_keeps_exact_opening_and_fifo_followup() {
    stop_ahead_of_promotion(false).await;
}

#[tokio::test]
async fn stop_ahead_of_resume_promotion_keeps_opening_after_a_failed_generation() {
    stop_ahead_of_promotion(true).await;
}

/// Hold the actor's mailbox so Stop is demonstrably in front of the drainer's
/// command but neither has run yet. The forbidden fake harness panics on argv.
async fn stop_ahead_of_promotion(failed_launch: bool) {
    let (_tmp, d) = scratch_daemon();
    let (rec, intent) = lightweight_opening(&d, "planning", PATH_OPENING);
    let id = rec.id.clone();
    if failed_launch {
        let _gate = d.admission.lock().unwrap();
        let seq = d.reg.reserve_opening(&id, &intent).unwrap().unwrap();
        let claimed = d.reg.claim_opening(&id, seq).unwrap().unwrap();
        d.reg.insert_launch(&id, 1).unwrap();
        d.hold_unstarted(&rec, claimed, true).unwrap();
        d.reg
            .set_lifecycle(
                &id,
                &Lifecycle::Failed {
                    message: "launch journal unavailable".into(),
                },
            )
            .unwrap();
        let mut resumed = LaunchIntent::default();
        resumed.merge_held(d.reg.held_prompts(&id).unwrap());
        d.reg.schedule(&id, None, Some(&resumed), true).unwrap();
    }
    let followup = "second owner text\n  ";
    assert!(
        d.add_queued_prompt(
            &id,
            Prompt {
                files: None,
                text: followup.into(),
                mode: SendMode::FollowUp,
                origin: Origin::Human
            }
        )
        .unwrap()
    );
    let mut handle = start(d.clone(), id.clone(), Boot::Dormant);
    let (tx, mut rx) = mpsc::unbounded_channel();
    handle.tx = tx.clone();
    install_handle(&d, id.clone(), handle);
    let (reply, receipt) = oneshot::channel();
    tx.send(Cmd::Stop {
        mode: StopMode::Kill,
        conversation_generation: None,
        reply,
    })
    .unwrap();
    d.drain_queue();
    assert_eq!(
        d.reg.require_agent(&id).unwrap().lifecycle,
        Lifecycle::Starting
    );
    assert!(d.reg.queue().unwrap().is_empty());
    assert!(
        !d.add_queued_prompt(
            &id,
            Prompt {
                files: None,
                text: "too late".into(),
                mode: SendMode::Auto,
                origin: Origin::Human
            }
        )
        .unwrap()
    );
    let mut actor = Actor::new(d.clone(), id.clone(), Arc::default());
    actor.command(rx.try_recv().unwrap()).await;
    receipt.await.unwrap().unwrap();
    let admitted = rx.try_recv().unwrap();
    assert!(matches!(admitted, Cmd::AdmittedOpening { .. }));
    actor.command(admitted).await;
    let held = d.reg.held_prompts(&id).unwrap();
    assert_eq!(
        held.iter().map(|p| p.text.as_str()).collect::<Vec<_>>(),
        [PATH_OPENING, followup]
    );
    assert!(held.iter().all(|p| p.origin == Origin::Human));
    assert_eq!(
        d.reg.latest_launch(&id).unwrap().map(|l| l.n),
        failed_launch.then_some(1)
    );
    assert!(
        d.owner_row(&d.reg.require_agent(&id).unwrap())
            .unwrap()
            .held_recovery
            .is_some()
    );
}

#[tokio::test]
async fn shutdown_after_reservation_holds_it_without_claiming() {
    let (_tmp, d) = scratch_daemon();
    let (rec, intent) = lightweight_opening(&d, "planning", PATH_OPENING);
    let seq = d.reg.reserve_opening(&rec.id, &intent).unwrap().unwrap();
    d.begin_shutdown();
    let mut actor = Actor::new(d.clone(), rec.id.clone(), Arc::default());
    actor
        .command(Cmd::AdmittedOpening {
            seq,
            boundary: None,
        })
        .await;
    actor.shutdown().await;
    assert_eq!(d.reg.held_prompts(&rec.id).unwrap()[0].text, PATH_OPENING);
    assert!(d.reg.claim_opening(&rec.id, seq).unwrap().is_none());
    assert!(d.reg.latest_launch(&rec.id).unwrap().is_none());
    assert!(matches!(
        d.reg.require_agent(&rec.id).unwrap().lifecycle,
        Lifecycle::Failed { .. }
    ));
}

#[tokio::test]
async fn explicit_project_options_rechecked_on_admission_hold_exact_opening() {
    use crate::daemon::test_support::{director_record, record};
    use demi_adapters::pi::PiHarness;
    use demi_protocol::project::ProjectCreateParams;

    let (_tmp, mut d) = scratch_daemon();
    let root = director_record("director".into());
    d.reg.insert_agent(&root).unwrap();
    let mut lead = record("explicit".into());
    lead.lifecycle = Lifecycle::Queued;
    lead.parent_id = Some(root.id.clone());
    lead.cwd = d.cfg.paths.agent_dir(&lead.id).join("planning");
    lead.spec.cwd = lead.cwd.clone();
    let opening = Prompt {
        files: None,
        text: PATH_OPENING.into(),
        mode: SendMode::Auto,
        origin: Origin::Human,
    };
    let intent = LaunchIntent {
        prompt: Some(opening.clone()),
        followups: vec![],
    };
    let p = ProjectCreateParams {
        files: None,
        director_id: root.id,
        operation_id: crate::util::ulid(),
        text: opening.text.clone(),
        model: Some("exact/model".into()),
        thinking: None,
        repository: None,
        mcp: None,
    };
    let (created, _) = d
        .reg
        .insert_lightweight_project(&p, &mut lead, &intent, None, None)
        .unwrap();
    let cfg = &mut Arc::get_mut(&mut d).unwrap().cfg;
    cfg.harness = Arc::new(PiHarness {
        command: vec!["pi".into(), "--provider".into(), "changed".into()],
        data: cfg.paths.data.clone(),
    });
    let seq = d.reg.reserve_opening(&lead.id, &intent).unwrap().unwrap();
    let mut actor = Actor::new(d.clone(), lead.id.clone(), Arc::default());
    actor
        .command(Cmd::AdmittedOpening {
            seq,
            boundary: None,
        })
        .await;
    assert!(
        matches!(actor.record().unwrap().lifecycle, Lifecycle::Failed { message } if message.contains("overrides are unavailable"))
    );
    assert!(d.reg.latest_launch(&lead.id).unwrap().is_none());
    let held = d.reg.held_prompts(&lead.id).unwrap();
    assert_eq!(held.len(), 1);
    assert_eq!(held[0].text, opening.text);
    assert!(
        d.owner_row(&actor.record().unwrap())
            .unwrap()
            .held_recovery
            .is_some()
    );
    assert_eq!(d.create_lightweight_project(p).await.unwrap(), created);
    assert_eq!(d.reg.held_prompts(&lead.id).unwrap().len(), 1);
}

#[tokio::test]
async fn closing_preserves_only_unwritten_human_opening_inputs_in_order() {
    let slash = "/tmp/a second path";
    let tail = "one last detail";
    let prompt = |text: &str, origin| Prompt {
        files: None,
        text: text.into(),
        mode: SendMode::Auto,
        origin,
    };
    for (index, phase) in [
        "before staging",
        "staged",
        "possible write",
        "all journaled",
    ]
    .into_iter()
    .enumerate()
    {
        let mut world = ConnectedActor::new(&format!("opening-{index}"));
        let actor = &mut world.actor;
        if phase == "before staging" {
            actor.d.begin_shutdown();
        }
        actor.stage_project_opening(
            LaunchIntent {
                prompt: Some(prompt(PATH_OPENING, Origin::Human)),
                followups: vec![
                    prompt(slash, Origin::Human),
                    prompt("not owner text", Origin::Director),
                    prompt(tail, Origin::Human),
                ],
            },
            None,
        );
        if matches!(phase, "possible write" | "all journaled") {
            actor.pump_staged_input();
        }
        if phase == "all journaled" {
            actor
                .control_response(
                    "request-1".into(),
                    Ok(demi_adapters::driver::ControlResponse::Commands(vec![])),
                )
                .await;
            actor.pump_staged_input();
        }
        actor.d.begin_shutdown();
        actor.abort_input("daemon is shutting down");
        actor.abort_input("daemon is shutting down again");
        let held = actor.d.reg.held_prompts(&actor.id).unwrap();
        let texts: Vec<_> = held.iter().map(|p| p.text.as_str()).collect();
        assert!(held.iter().all(|p| p.origin == Origin::Human));
        if phase == "all journaled" {
            assert!(held.is_empty());
        } else if phase == "possible write" {
            // The original prompt was journaled; the read-only catalogue
            // command being journaled cannot consume its followup text.
            assert_eq!(texts, [slash, tail]);
            assert!(actor.awaiting_input);
            assert!(
                world
                    .encoded
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|cmd| matches!(cmd, HarnessCommand::GetCommands))
            );
        } else {
            assert_eq!(
                texts,
                [PATH_OPENING, slash, tail],
                "{phase}: save exactly once in FIFO order"
            );
            assert!(!actor.awaiting_input);
            assert!(
                crate::journal::read_log(&world.journal, 0)
                    .unwrap()
                    .is_empty()
            );
        }
    }
}

#[tokio::test]
async fn send_cannot_consume_held_opening_from_failed_writer_with_output_to_drain() {
    let mut world = ConnectedActor::new("planning");
    let actor = &mut world.actor;
    let opening = Prompt {
        files: None,
        text: PATH_OPENING.into(),
        mode: SendMode::Auto,
        origin: Origin::Human,
    };
    actor
        .d
        .reg
        .set_held_prompts(&actor.id, std::slice::from_ref(&opening))
        .unwrap();
    actor.fail_transport("model confirmation failed; no prompt sent".into());
    assert!(
        actor.conn.is_some(),
        "the failed writer has not yet drained/reaped"
    );
    let (reply, response) = oneshot::channel();
    actor
        .send(
            Prompt {
                text: "send while draining".into(),
                ..opening
            },
            reply,
            None,
        )
        .await;
    assert!(
        response
            .await
            .unwrap()
            .unwrap_err()
            .contains("writer input is closed")
    );
    let held = actor.d.reg.held_prompts(&actor.id).unwrap();
    assert_eq!(held.len(), 1);
    assert_eq!(held[0].text, PATH_OPENING);
    assert!(world.encoded.lock().unwrap().is_empty());
}

#[tokio::test(start_paused = true)]
async fn missing_mcp_extension_times_out_without_writing_input() {
    let mut world = ConnectedActor::new("planning");
    let error = world
        .actor
        .confirm_project_mcp(&"a".repeat(64))
        .await
        .unwrap_err();
    assert!(error.contains("MCP") && error.contains("no prompt sent"));
    assert!(world.encoded.lock().unwrap().is_empty());
}

#[tokio::test]
async fn explicit_project_model_checks_only_the_correlated_writer_state() {
    use crate::daemon::test_support::FakeDriver;
    use crate::journal::Journal;
    use demi_adapters::driver::{ControlResponse, Output};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    let expected = "owner/exact";
    for model in [Some(expected), Some("different/provider"), None] {
        let mut world = ConnectedActor::new("planning");
        let (stdin, peer_in) = tokio::io::duplex(64);
        let (stdout, mut peer_out) = tokio::io::duplex(64);
        world.actor.conn = Some(Stdio::new(
            Journal::create(&world.journal.with_extension("state")).unwrap(),
            stdin,
            stdout,
            tokio::io::empty(),
        ));
        let state = |id: &str, model: Option<&str>| Output::Control {
            request_id: id.into(),
            result: Ok(ControlResponse::SessionState {
                model: model.map(str::to_owned),
                thinking: Some("low".into()),
                session_name: None,
                session_file: None,
                quiescent: true,
            }),
        };
        world.actor.codec = Some(Box::new(FakeDriver {
            encoded: world.encoded.clone(),
            outputs: vec![
                state("unrelated", Some(expected)),
                state("request-0", model),
            ],
            ..FakeDriver::default()
        }));
        let verify = world.actor.confirm_launch_model(expected);
        let reply = async {
            let mut line = String::new();
            BufReader::new(peer_in).read_line(&mut line).await.unwrap();
            assert_eq!(line, "line-0\n");
            peer_out.write_all(b"state\n").await.unwrap();
        };
        let (verified, ()) = tokio::time::timeout(Duration::from_secs(1), async {
            tokio::join!(verify, reply)
        })
        .await
        .unwrap();
        if model == Some(expected) {
            verified.unwrap();
        } else {
            let error = verified.unwrap_err();
            assert!(error.contains("not requested model owner/exact; no prompt sent"));
        }
        let row = world
            .actor
            .d
            .reg
            .row(&world.actor.record().unwrap())
            .unwrap();
        assert_eq!(row.model.as_deref(), model);
        assert_eq!(row.thinking.as_deref(), Some("low"));
        assert_eq!(*world.encoded.lock().unwrap(), [HarnessCommand::GetState]);
    }
}

#[tokio::test]
async fn opening_path_is_staged_as_prompt_without_waiting_for_catalogue() {
    let mut world = ConnectedActor::new("opening-path");
    world.actor.stage_project_opening(
        LaunchIntent {
            prompt: Some(Prompt {
                files: None,
                text: PATH_OPENING.into(),
                mode: SendMode::Auto,
                origin: Origin::Human,
            }),
            followups: vec![],
        },
        None,
    );
    world.actor.pump_staged_input();
    let encoded = world.encoded.lock().unwrap();
    assert!(
        matches!(encoded.as_slice(), [HarnessCommand::Send { text, mode: SendMode::Auto, origin: Origin::Human }] if text == PATH_OPENING)
    );
    assert!(world.actor.awaiting_input);
}
