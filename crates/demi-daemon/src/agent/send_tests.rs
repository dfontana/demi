//! Focused coverage for send receipts and shared relaunch admission.
use super::connected_actor::ConnectedActor;
use super::send::InputPolicy;
use super::*;
use crate::daemon::test_support::FakeDriver;
use demi_adapters::driver::{ControlResponse, Output};
use demi_protocol::control::AgentCommand;
use demi_protocol::control::CommandAction;
use demi_protocol::control::CommandSource;
use demi_protocol::event::QueuedMessage;

fn prompt_command(name: &str, action: CommandAction) -> AgentCommand {
    AgentCommand {
        name: name.into(),
        description: None,
        source: CommandSource::Extension,
        action,
    }
}

#[tokio::test]
async fn revision_does_not_cross_a_conversation_change_or_interrupt() {
    let mut world = ConnectedActor::new("review-receipts");
    let target = demi_protocol::artifact::ArtifactPublication {
        instance: "private-instance".into(),
        edition: 4,
    };
    for generation in [1, 0] {
        let (reply, _receipt) = oneshot::channel();
        let (rejected, rejection) = oneshot::channel();
        world
            .actor
            .command(Cmd::Rpc {
                command: Box::new(Cmd::ArtifactFeedback {
                    conversation_generation: Some(generation),
                    text: "Please revise.".into(),
                    revision: Some(target.clone()),
                    reply,
                }),
                require_eligible: false,
                rejected,
            })
            .await;
        if generation != 0 {
            assert!(matches!(
                rejection.await,
                Ok(AdmissionRejection::Refused(_))
            ));
            assert!(world.actor.receipts.reviews.is_empty());
            assert!(world.encoded.lock().unwrap().is_empty());
        } else {
            assert!(rejection.await.is_err());
        }
    }
    assert_eq!(world.actor.receipts.reviews.get("request-0"), Some(&target));
    assert!(
        matches!(world.encoded.lock().unwrap().as_slice(), [HarnessCommand::Send {
        text, mode: SendMode::FollowUp, origin: Origin::Human
    }] if text == "Please revise.")
    );
    world.actor.interrupt(None, false).await.unwrap();
    assert!(world.actor.receipts.reviews.is_empty());
}

#[tokio::test]
async fn reserved_panel_send_refused_before_live_preflight_and_after_staged_catalogue() {
    let mut world = ConnectedActor::new("panel-send");
    world.actor.d.panels.test_discovered(&world.actor.id);
    let prompt = Prompt {
        files: None,
        text: "/inventory local".into(),
        mode: SendMode::Auto,
        origin: Origin::Demi,
    };
    let (reply, rx) = oneshot::channel();
    world.actor.send_running(
        prompt.clone(),
        Disposition::Sent,
        Some(reply),
        InputPolicy::Staged,
    );
    assert!(rx.await.unwrap().unwrap_err().contains("owner-TUI only"));
    let (reply, rx) = oneshot::channel();
    world.actor.receipts.controls.insert(
        "pending".into(),
        PendingControl::SendPreflight {
            prompt,
            disposition: Disposition::Sent,
            reply: Some(reply),
            opening_index: None,
        },
    );
    world
        .actor
        .control_response(
            "pending".into(),
            Ok(ControlResponse::Commands(vec![prompt_command(
                "inventory",
                CommandAction::Prompt,
            )])),
        )
        .await;
    assert!(rx.await.unwrap().unwrap_err().contains("owner-TUI only"));
    assert!(world.encoded.lock().unwrap().is_empty());
    assert!(
        crate::journal::read_log(&world.journal, 0)
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn tree_actor_rechecks_live_eligibility_before_encoding_or_resetting_idle() {
    let mut w = ConnectedActor::new("tree-drift");
    let idle_since = Instant::now();
    w.actor.idle_since = Some(idle_since);

    // The selected active turn may have settled while confirmation was open.
    let (reply, receipt) = oneshot::channel();
    let (skip, skipped) = oneshot::channel();
    w.actor
        .command(Cmd::Rpc {
            command: Box::new(Cmd::Interrupt {
                conversation_generation: None,
                reply,
            }),
            require_eligible: true,
            rejected: skip,
        })
        .await;
    assert!(
        matches!(skipped.await.unwrap(), AdmissionRejection::Skipped(reason) if reason.contains("no active turn"))
    );
    assert!(receipt.await.is_err());
    assert_eq!(w.actor.idle_since, Some(idle_since));

    // A new input may start before an idle snapshot reaches the actor.
    w.actor.status = RunStatus::Thinking;
    let (reply, receipt) = oneshot::channel();
    let (skip, skipped) = oneshot::channel();
    w.actor
        .command(Cmd::Rpc {
            command: Box::new(Cmd::Compact {
                instructions: None,
                conversation_generation: None,
                reply,
            }),
            require_eligible: true,
            rejected: skip,
        })
        .await;
    assert!(
        matches!(skipped.await.unwrap(), AdmissionRejection::Skipped(reason) if reason.contains("not live and idle"))
    );
    assert!(receipt.await.is_err());

    // A registered compact command owns its receipt before a native start
    // event appears; don't let a stale active snapshot abort it.
    let (compact, _receipt) = oneshot::channel();
    w.actor
        .receipts
        .controls
        .insert("compact".into(), PendingControl::Compact(compact));
    let (reply, receipt) = oneshot::channel();
    let (skip, skipped) = oneshot::channel();
    w.actor
        .command(Cmd::Rpc {
            command: Box::new(Cmd::Interrupt {
                conversation_generation: None,
                reply,
            }),
            require_eligible: true,
            rejected: skip,
        })
        .await;
    assert!(
        matches!(skipped.await.unwrap(), AdmissionRejection::Skipped(reason) if reason.contains("compacting"))
    );
    assert!(receipt.await.is_err());
    assert!(w.encoded.lock().unwrap().is_empty());
    assert!(crate::journal::read_log(&w.journal, 0).unwrap().is_empty());
}

#[tokio::test]
async fn agent_send_proves_refusal_only_at_the_live_compaction_gate() {
    let mut w = ConnectedActor::new("send-compaction-gate");
    let a = &mut w.actor;
    let (compact, _receipt) = oneshot::channel();
    a.receipts
        .controls
        .insert("compact".into(), PendingControl::Compact(compact));
    assert!(matches!(a.send_probe(1), SendProbe::Blocked));
    assert!(matches!(a.send_probe(2), SendProbe::Unavailable));

    for origin in [Origin::Agent, Origin::Director] {
        let (reply, _receipt) = oneshot::channel();
        let (rejected, rejection) = oneshot::channel();
        a.command(Cmd::Rpc {
            command: Box::new(Cmd::Send {
                conversation_generation: None,
                fenced_human: false,
                text: "not a durable prompt".into(),
                mode: SendMode::Auto,
                origin,
                reply,
            }),
            require_eligible: false,
            rejected,
        })
        .await;
        assert_eq!(
            rejection.await.unwrap(),
            AdmissionRejection::SendBlockedByCompaction
        );
    }
    assert!(a.d.reg.held_prompts(&a.id).unwrap().is_empty());
    assert!(w.encoded.lock().unwrap().is_empty());
    assert!(crate::journal::read_log(&w.journal, 0).unwrap().is_empty());

    a.receipts.controls.clear();
    a.compaction_queued = 1;
    assert!(matches!(a.send_probe(1), SendProbe::Blocked));
    a.compaction_queued = 0;
    assert!(matches!(a.send_probe(1), SendProbe::Ready));
}

#[tokio::test]
async fn runtime_distinguishes_actionable_dialogs_from_stale_wait_status() {
    let mut w = ConnectedActor::new("dialog-readiness");
    let a = &mut w.actor;
    a.status = RunStatus::WaitingInput;
    assert!(!a.runtime().tree_interruptible());
    assert!(!a.runtime().holds_deliveries(false));

    // A dialog can open at Idle without a turn or a pending write.
    a.status = RunStatus::Idle;
    a.codec = Some(Box::new(FakeDriver {
        open_requests: true,
        ..Default::default()
    }));
    assert!(a.runtime().tree_interruptible());
    let runtime = a.runtime();
    assert!(runtime.holds_deliveries(false));
    assert!(!runtime.busy_for_notifications(false));
    assert!(runtime.retirement_blocked());
    assert!(runtime.park_needs_interrupt());
    assert!(!runtime.park_idle_candidate());
    assert!(!runtime.ready_for_post_record_actions());
}

#[tokio::test]
async fn runtime_distinguishes_a_turn_receipt_from_an_unrelated_control() {
    let mut w = ConnectedActor::new("receipt-readiness");
    let a = &mut w.actor;
    a.receipts.controls.insert(
        "commands".into(),
        PendingControl::Commands(oneshot::channel().0),
    );
    let runtime = a.runtime();
    assert!(runtime.busy_for_notifications(false));
    assert!(!runtime.park_idle_candidate());
    assert!(!runtime.holds_deliveries(false));
    assert!(runtime.ready_for_new_turn());
    assert!(!runtime.manual_compaction_blocked());
    assert!(!runtime.retirement_blocked());

    a.receipts.controls.clear();
    a.receipts.controls.insert(
        "prompt".into(),
        PendingControl::CompactionPrompt(Prompt {
            files: None,
            text: "last queued message".into(),
            mode: SendMode::Auto,
            origin: Origin::Demi,
        }),
    );
    let runtime = a.runtime();
    // The last dequeue emptied the queue but its receipt still gates input.
    assert!(runtime.compaction_blocks_live_send());
    assert!(runtime.holds_deliveries(false));
    assert!(!runtime.ready_for_new_turn());
    assert!(runtime.ready_for_post_record_actions());

    a.conn = None;
    assert!(a.runtime().busy_for_notifications(true));
    assert!(
        !a.runtime().holds_deliveries(true),
        "a parked writer can wake on push"
    );
}

#[tokio::test]
async fn runtime_keeps_distinct_status_rules_for_attach_park_and_drain() {
    let mut w = ConnectedActor::new("status-readiness");
    w.actor.status = RunStatus::Starting;
    let runtime = w.actor.runtime();
    assert!(runtime.attach_idle_candidate());
    assert!(!runtime.park_idle_candidate());
    assert!(runtime.holds_deliveries(false));

    w.actor.status = RunStatus::Error;
    let runtime = w.actor.runtime();
    assert!(runtime.compaction_drain_barriers_clear());
    assert!(runtime.manual_compaction_blocked());
    assert!(runtime.park_needs_interrupt());
    assert!(!runtime.ready_for_new_turn());
    assert!(!runtime.holds_deliveries(false));
    assert!(!runtime.attach_idle_candidate());
}

#[tokio::test]
async fn tree_interrupt_returns_held_tail_but_never_invents_a_queue_receipt() {
    let mut w = ConnectedActor::new("tree-interrupt-tail");
    w.actor.status = RunStatus::Thinking;
    let held = [Prompt {
        files: None,
        text: "unsent tail".into(),
        mode: SendMode::Auto,
        origin: Origin::Human,
    }];
    w.actor.d.reg.set_held_prompts(&w.actor.id, &held).unwrap();
    w.actor.compaction_queued = 1;
    let (reply, receipt) = oneshot::channel();
    let (skip, skipped) = oneshot::channel();
    w.actor
        .command(Cmd::Rpc {
            command: Box::new(Cmd::Interrupt {
                conversation_generation: None,
                reply,
            }),
            require_eligible: true,
            rejected: skip,
        })
        .await;
    assert!(skipped.await.is_err());
    assert!(matches!(
        w.encoded.lock().unwrap().as_slice(),
        [HarnessCommand::Interrupt]
    ));
    // Lose the writer before any native queue receipt (guarded path only).
    w.actor.receipts.release_on_exit();
    assert!(
        receipt
            .await
            .unwrap()
            .unwrap_err()
            .contains("before the interrupt's native queue receipt")
    );
    assert_eq!(w.actor.d.reg.held_prompts(&w.actor.id).unwrap().len(), 1);

    let returned = w
        .actor
        .cleared_queue_receipt(vec!["native queued".into()], None, true)
        .unwrap();
    assert_eq!(returned.cleared, ["native queued", "unsent tail"]);
    assert_eq!(returned.held_queue_warning, None);
    assert!(w.actor.d.reg.held_prompts(&w.actor.id).unwrap().is_empty());

    w.actor.d.reg.set_held_prompts(&w.actor.id, &held).unwrap();
    // A tail that can't be taken stays held; don't discard native text.
    w.actor.compaction_queued = 2;
    let partial = w
        .actor
        .cleared_queue_receipt(
            vec!["native queued".into()],
            Some("one sender unknown".into()),
            true,
        )
        .unwrap();
    assert_eq!(
        partial.native_queue_warning.as_deref(),
        Some("one sender unknown")
    );
    assert_eq!(partial.cleared, ["native queued"]);
    assert!(partial.held_queue_warning.is_some());
    assert_eq!(w.actor.compaction_queued, 0);
    assert_eq!(w.actor.d.reg.held_prompts(&w.actor.id).unwrap().len(), 1);
}

#[tokio::test]
async fn reordered_queue_receipts_only_apply_the_matching_clear_mode() {
    async fn receive(w: &mut ConnectedActor, output: Output) {
        w.actor.codec = Some(Box::new(FakeDriver {
            encoded: w.encoded.clone(),
            outputs: vec![output],
            ..FakeDriver::default()
        }));
        w.actor
            .record_frame(Dir::Out, b"normalized test output".to_vec())
            .await;
    }

    let mut w = ConnectedActor::new("clear-receipt-order");
    let (reply, mut interrupt) = oneshot::channel();
    w.actor.interrupt(Some(reply), false).await.unwrap();
    let (reply, mut refused) = oneshot::channel();
    w.actor.dequeue(reply).await;
    let (reply, mut dequeue) = oneshot::channel();
    w.actor.dequeue(reply).await;

    let refused_clear = Output::QueueClearFailed {
        request_id: "request-1".into(),
        error: "queue unavailable".into(),
    };
    receive(&mut w, refused_clear.clone()).await;
    assert_eq!(
        refused.try_recv().unwrap().unwrap_err(),
        "queue unavailable"
    );
    receive(&mut w, refused_clear).await;
    assert!(matches!(
        interrupt.try_recv(),
        Err(oneshot::error::TryRecvError::Empty)
    ));

    let success = |id: &str, peer_text: &str| Output::QueueCleared {
        request_id: id.into(),
        owner: vec!["owner".into()],
        warning: None,
        others: vec![QueuedMessage {
            text: peer_text.into(),
            follow_up: true,
            origin: Some(Origin::Agent),
        }],
    };
    receive(&mut w, success("request-2", "put peer text back")).await;
    assert_eq!(dequeue.try_recv().unwrap().unwrap().cleared, ["owner"]);
    receive(&mut w, success("request-2", "duplicate peer text")).await;
    assert!(matches!(
        interrupt.try_recv(),
        Err(oneshot::error::TryRecvError::Empty)
    ));

    receive(&mut w, success("request-0", "return peer text")).await;
    assert_eq!(
        interrupt.try_recv().unwrap().unwrap().cleared,
        ["owner", "[queued by an agent] return peer text"]
    );
    assert!(matches!(
        w.encoded.lock().unwrap().as_slice(),
        [HarnessCommand::Interrupt, HarnessCommand::Dequeue, HarnessCommand::Dequeue,
         HarnessCommand::Send { text, mode: SendMode::FollowUp, origin: Origin::Agent }]
            if text == "put peer text back"
    ));
}

#[tokio::test]
async fn direct_batch_capacity_refusal_does_not_journal_or_mark_the_prompt() {
    let mut world = ConnectedActor::new("direct-capacity");
    let conn = world.actor.conn.as_mut().unwrap();
    for _ in 0..super::stdio::INPUT_LINES - 1 {
        conn.push(b"reserved slot".to_vec(), None, None);
    }

    // The first frame fits but the complete direct command doesn't.
    let error = world
        .actor
        .queue_lines(
            vec!["first frame".into(), "second frame".into()],
            None,
            Some("prompt"),
            InputPolicy::Direct,
            None,
        )
        .unwrap_err();
    assert_eq!(error, "harness input queue is full");
    assert!(!world.actor.awaiting_input);
    assert!(world.actor.pending_prompts.is_empty());
    assert_eq!(
        world.actor.record().unwrap().last_status_before_interrupt,
        None
    );
    assert!(
        crate::journal::read_log(&world.journal, 0)
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn accepted_staged_prompt_is_not_journaled_until_pipe_enqueue() {
    let mut world = ConnectedActor::new("staged-prompt");
    // A bad suffix must not stage even its valid prefix.
    assert_eq!(
        world.actor.queue_lines(
            vec!["valid prefix".into(), "not one\nframe".into()],
            None,
            Some("prompt"),
            InputPolicy::Staged,
            None,
        ),
        Err("invalid or oversized harness command".into())
    );
    assert!(!world.actor.conn.as_ref().unwrap().input_pending());
    world.actor.send_running(
        Prompt {
            files: None,
            text: "accepted prompt".into(),
            mode: SendMode::Auto,
            origin: Origin::Demi,
        },
        Disposition::Sent,
        None,
        InputPolicy::Staged,
    );

    assert!(
        crate::journal::read_log(&world.journal, 0)
            .unwrap()
            .is_empty()
    );
    assert!(world.actor.pending_prompts.is_empty());
    assert_eq!(
        world.actor.record().unwrap().last_status_before_interrupt,
        None,
        "do not persist a possible-consumption marker while only staged"
    );
    assert!(world.actor.conn.as_ref().unwrap().input_pending());

    world.actor.pump_staged_input();
    let logged = crate::journal::read_log(&world.journal, 0).unwrap();
    assert_eq!(logged.len(), 1);
    assert_eq!(logged[0].dir, Dir::In);
    assert_eq!(logged[0].body, b"line-0");
    assert!(world.actor.pending_prompts.contains("request-0"));
    assert_eq!(
        world.actor.record().unwrap().last_status_before_interrupt,
        Some(RunStatus::Thinking)
    );
}

#[tokio::test]
async fn attach_waits_for_staged_preflight_and_following_prompts() {
    let mut world = ConnectedActor::new("attach-staged-input");
    world.actor.attach.lease = Some(crate::attach::Lease::new(
        &world.actor.d.cfg,
        &world.actor.record().unwrap(),
        false,
    ));
    for text in ["/custom continue", "after preflight"] {
        world.actor.send_running(
            Prompt {
                files: None,
                text: text.into(),
                mode: SendMode::Auto,
                origin: Origin::Demi,
            },
            Disposition::Sent,
            None,
            InputPolicy::Staged,
        );
    }

    // The fake driver's last sample is idle, and no prompt has reached the
    // bounded pipe. The staged inputs alone must keep the lease waiting.
    assert!(!world.actor.awaiting_input);
    let runtime = world.actor.runtime();
    assert!(!runtime.ready_for_new_turn());
    assert!(!runtime.ready_for_post_record_actions());
    assert!(runtime.holds_deliveries(false));
    world.actor.attach_poll().await;
    assert!(!world.actor.attach.closed);
    world.actor.pump_staged_input();
    assert_eq!(world.stdin_write().await, "line-0\n");
    assert!(!world.actor.awaiting_input);
    world.actor.attach_poll().await;
    assert!(!world.actor.attach.closed);
    assert_eq!(
        world.actor.attach.lease.as_ref().unwrap().status.state,
        LeaseState::Releasing
    );
    assert_eq!(
        world.encoded.lock().unwrap().len(),
        2,
        "no idle probe jumped ahead of the preflight"
    );

    world
        .actor
        .control_response(
            "request-0".into(),
            Ok(ControlResponse::Commands(vec![prompt_command(
                "custom",
                CommandAction::Prompt,
            )])),
        )
        .await;
    world.actor.release_staged_barrier_if_done();
    world.actor.pump_staged_input();
    // The earlier ordinary send was encoded before the preflight returned;
    // on the wire it still follows the slash prompt.
    assert_eq!(world.stdin_write().await, "line-2\n");
    assert_eq!(world.stdin_write().await, "line-1\n");
    world.actor.attach_poll().await;
    assert!(!world.actor.attach.closed, "receipts are still outstanding");
    for id in ["request-2", "request-1"] {
        world.actor.prompt_received(id);
        world
            .actor
            .control_response(
                id.into(),
                Ok(ControlResponse::Prompt {
                    handled: false,
                    started: true,
                }),
            )
            .await;
    }
    world.actor.attach_poll().await;
    assert!(world.actor.attach.closed);
    assert_eq!(world.read_stdin().await, "");
}

#[tokio::test]
async fn no_reply_send_preflight_validates_then_writes_follow_up() {
    let mut world = ConnectedActor::new("send-test");
    world.actor.send_running(
        Prompt {
            files: None,
            text: "/custom continue".into(),
            mode: SendMode::FollowUp,
            origin: Origin::Demi,
        },
        Disposition::Sent,
        None,
        InputPolicy::Direct,
    );

    let logged = crate::journal::read_log(&world.journal, 0).unwrap();
    assert_eq!(logged.len(), 1);
    assert_eq!(logged[0].dir, Dir::In);
    assert_eq!(logged[0].body, b"line-0");
    assert_eq!(world.stdin_write().await, "line-0\n");
    assert!(matches!(
        world.actor.receipts.controls.get("request-0"),
        Some(PendingControl::SendPreflight { reply: None, .. })
    ));

    world
        .actor
        .control_response(
            "request-0".into(),
            Ok(ControlResponse::Commands(vec![prompt_command(
                "custom",
                CommandAction::Prompt,
            )])),
        )
        .await;
    assert_eq!(
        world.actor.record().unwrap().last_status_before_interrupt,
        Some(RunStatus::Thinking),
        "possible started turn is durable before stdin writes"
    );
    assert_eq!(world.stdin_write().await, "line-1\n");
    assert!(matches!(
        world.actor.receipts.controls.get("request-1"),
        Some(PendingControl::Prompt {
            reply: None,
            disposition: Disposition::Sent,
        })
    ));
    assert_eq!(
        *world.encoded.lock().unwrap(),
        [
            HarnessCommand::GetCommands,
            HarnessCommand::Send {
                text: "/custom continue".into(),
                mode: SendMode::FollowUp,
                origin: Origin::Demi,
            },
        ]
    );

    world
        .actor
        .control_response(
            "request-1".into(),
            Ok(ControlResponse::Prompt {
                handled: false,
                started: true,
            }),
        )
        .await;
    assert!(world.actor.receipts.controls.is_empty());
}
