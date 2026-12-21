use super::*;
use demi_protocol::agent::RunStatus;
use demi_protocol::authority::TakeArchiveParams;
use demi_protocol::event::{AgentEvent, QueuedMessage};

#[tokio::test]
async fn live_handoff_protects_late_questions_settlement_and_activity_with_exact_receipts() {
    let (tmp, d) = scratch_daemon();
    let t = tree(&d);
    let mut owner = Peer::new(&d, "tui", None).await;
    let mut root = Peer::new(&d, "mcp", Some(&t.root.id)).await;
    let take: TransferReceipt = owner
        .result(rpc_method::PROJECT_TAKE_QUIET, json!(t.take(0, None)))
        .await;
    assert_eq!(take.disposition, TransferDisposition::Applied);
    let (h, mut rx) = crate::agent::Handle::stub_live_writer();
    install_handle(&d, t.worker.id.clone(), h);
    d.reg
        .set_lifecycle(&t.worker.id, &Lifecycle::Running)
        .unwrap();
    d.reg.set_status(&t.worker.id, RunStatus::Thinking).unwrap();
    d.reg.apply_live_event(
        &t.worker.id,
        &AgentEvent::Queue(vec![QueuedMessage {
            text: "private queued text".into(),
            follow_up: true,
            origin: Some(Origin::Human),
        }]),
    );
    let old = question("before", &t.worker.id, 1);
    d.reg.open_request(&old, 1).unwrap();
    let op = t.quiet(1);
    root.refusal(rpc_method::PROJECT_HANDBACK_LIVE, json!(op))
        .await;
    let handed: TransferReceipt = owner
        .result(rpc_method::PROJECT_HANDBACK_LIVE, json!(op))
        .await;
    assert_eq!(handed.disposition, TransferDisposition::Applied);
    assert_eq!(handed.authority.revision, 2);
    let status: ProjectAuthorityResult = owner
        .result(rpc_method::PROJECT_AUTHORITY, json!({"leadId":t.lead.id}))
        .await;
    assert_eq!(status.protected_members, std::slice::from_ref(&t.worker.id));
    owner
        .refusal(rpc_method::PROJECT_HANDBACK_QUIET, json!(op))
        .await;
    let duplicate: TransferReceipt = owner
        .result(rpc_method::PROJECT_HANDBACK_LIVE, json!(op))
        .await;
    assert_eq!(duplicate, handed);
    let late = question("after", &t.worker.id, 2);
    d.reg.open_request(&late, 1).unwrap();
    for q in [&old, &late] {
        assert_eq!(
            d.reg.private_request(&q.id).unwrap(),
            Some(t.lead.id.clone())
        );
        root.refusal(rpc_method::REQUESTS_RESPOND,json!({"requestId":q.id,"response":{"kind":"elicitation","response":{"action":"decline"}}})).await;
    }
    let private: Vec<demi_protocol::interaction::InteractionRequest> =
        owner.result(rpc_method::REQUESTS_LIST, json!({})).await;
    assert_eq!(private.len(), 2);
    let listed: Vec<demi_protocol::interaction::InteractionRequest> =
        root.result(rpc_method::REQUESTS_LIST, json!({})).await;
    assert!(listed.is_empty());
    let detail: AgentDetail = root
        .result(rpc_method::AGENTS_GET, json!({"id":t.worker.id}))
        .await;
    assert!(detail.requests.is_empty() && detail.row.queued.is_empty());
    assert_eq!(detail.row.open_requests, 0);
    root.refusal(rpc_method::TRANSCRIPT_GET, json!({"id":t.worker.id}))
        .await;
    root.refusal(
        rpc_method::AGENTS_SEND,
        json!({"id":t.worker.id,"text":"not yet"}),
    )
    .await;
    owner
        .refusal(
            rpc_method::AGENTS_SEND,
            json!({"id":t.worker.id,"text":"not a shared run","authority":t.fence(2)}),
        )
        .await;
    let mut worker = Peer::new(&d, "mcp", Some(&t.worker.id)).await;
    worker
        .refusal(
            rpc_method::AGENTS_SEND,
            json!({"id":t.lead.id,"text":"do not inject into the delegated lead"}),
        )
        .await;
    assert!(rx.try_recv().is_err());
    for q in [&old, &late] {
        d.reg.claim_request_answer(&q.id).unwrap();
        d.reg
            .finish_request_answer_with_outcome(
                &q.id,
                true,
                Some(&ConfirmedOutcome {
                    request_id: q.id.clone(),
                    agent_id: t.worker.id.clone(),
                    text: "private decision".into(),
                }),
            )
            .unwrap();
    }
    assert!(d.reg.queued_returns().unwrap().is_empty());
    let restarted = crate::daemon::test_support::daemon(tmp.path());
    assert!(restarted.reg.protected_work(&t.worker.id).unwrap());
    assert_eq!(
        restarted
            .reg
            .authority_status(&t.lead.id, Some(&op.operation_id))
            .unwrap()
            .receipt,
        Some(handed)
    );
    settle(
        &restarted.reg,
        &t.worker,
        1,
        TurnStatus::Done,
        "private response",
    );
    assert!(
        restarted
            .reg
            .result_visible(&t.worker.id, true, Some(&t.root.id))
            .unwrap()
            .is_none()
    );
    assert_eq!(
        restarted
            .reg
            .result(&t.worker.id, true)
            .unwrap()
            .unwrap()
            .text,
        "private response"
    );
    assert!(restarted.existing_handle(&t.worker.id).is_none());

    let reason = "private crash diagnostics";
    restarted
        .reg
        .set_lifecycle(
            &t.worker.id,
            &Lifecycle::Interrupted {
                reason: Some(reason.into()),
            },
        )
        .unwrap();
    restarted
        .reg
        .apply_live_event(&t.worker.id, &AgentEvent::Queue(Vec::new()));
    assert!(
        restarted
            .reg
            .finish_protected_work(&t.worker.id, &Arc::default())
            .unwrap()
    );
    let mut restored_owner = Peer::new(&restarted, "tui", None).await;
    let mut director = Peer::new(&restarted, "mcp", Some(&t.root.id)).await;
    let target = json!({"id":t.worker.id});
    let detail: AgentDetail = restored_owner
        .result(rpc_method::AGENTS_GET, target.clone())
        .await;
    assert!(
        matches!(detail.row.lifecycle,Lifecycle::Interrupted{reason:Some(secret)} if secret==reason)
    );
    let detail: AgentDetail = director
        .result(rpc_method::AGENTS_GET, target.clone())
        .await;
    assert_eq!(
        detail.row.lifecycle,
        Lifecycle::Interrupted { reason: None }
    );
    for action in [
        json!({"kind":"copy_assistant_text"}),
        json!({"kind":"export_html","data":{}}),
    ] {
        director
            .refusal(
                rpc_method::AGENTS_CONTROL,
                json!({"id":t.worker.id,"action":action}),
            )
            .await;
    }
    director.refusal(rpc_method::ATTACH_BEGIN, target).await;
    assert!(restarted.existing_handle(&t.worker.id).is_none());
}

#[tokio::test]
async fn interrupted_without_settlement_keeps_private_diagnostics_but_needs_no_resume() {
    let (_tmp, d) = scratch_daemon();
    let t = tree(&d);
    let mut owner = Peer::new(&d, "tui", None).await;
    let _: TransferReceipt = owner
        .result(rpc_method::PROJECT_TAKE_QUIET, json!(t.take(0, None)))
        .await;
    d.reg
        .set_lifecycle(
            &t.worker.id,
            &Lifecycle::Failed {
                message: "sensitive failure".into(),
            },
        )
        .unwrap();
    let applied: TransferReceipt = owner
        .result(rpc_method::PROJECT_HANDBACK_LIVE, json!(t.quiet(1)))
        .await;
    assert_eq!(applied.disposition, TransferDisposition::Applied);
    assert!(!d.reg.protected_work(&t.worker.id).unwrap());
    let mut root = Peer::new(&d, "mcp", Some(&t.root.id)).await;
    let rows: Vec<demi_protocol::agent::AgentRow> =
        root.result(rpc_method::AGENTS_LIST, json!({})).await;
    assert!(rows.iter().any(|row| row.id == t.worker.id));
    assert!(!json!(rows).to_string().contains("sensitive failure"));
    root.refusal(rpc_method::TRANSCRIPT_GET, json!({"id":t.worker.id}))
        .await;
    assert!(d.existing_handle(&t.worker.id).is_none());
}

#[tokio::test]
async fn dormant_internal_input_and_never_started_tasks_cannot_join_later_shared_work() {
    let (_tmp, d) = scratch_daemon();
    let t = tree(&d);
    let mut owner = Peer::new(&d, "tui", None).await;
    let _: TransferReceipt = owner
        .result(rpc_method::PROJECT_TAKE_QUIET, json!(t.take(0, None)))
        .await;
    let input = crate::admission::Prompt {
        files: None,
        text: "private internal message".into(),
        mode: demi_protocol::daemon::SendMode::Auto,
        origin: Origin::Agent,
    };
    d.reg.set_held_prompts(&t.worker.id, &[input]).unwrap();
    let method = rpc_method::PROJECT_HANDBACK_LIVE;
    let refusal: TransferReceipt = owner.result(method, json!(t.quiet(1))).await;
    assert!(
        matches!(refusal.disposition,TransferDisposition::Refused{reason} if reason.contains("held branch input"))
    );
    assert_eq!(
        d.reg.held_prompts(&t.worker.id).unwrap()[0].text,
        "private internal message"
    );
    d.reg.set_held_prompts(&t.worker.id, &[]).unwrap();
    let mut unstarted = t.worker.clone();
    unstarted.id = "never-started".into();
    unstarted.name = "never-started".into();
    unstarted.spec.task = Some("unstarted private task".into());
    unstarted.lifecycle = Lifecycle::Stopped(demi_protocol::agent::StopReason::User);
    d.reg.insert_agent(&unstarted).unwrap();
    let refusal: TransferReceipt = owner.result(method, json!(t.quiet(1))).await;
    assert!(
        matches!(refusal.disposition,TransferDisposition::Refused{reason} if reason.contains("canceled first task"))
    );
    assert_eq!(refusal.authority.handler, ProjectHandler::Owner);
    assert!(d.existing_handle(&unstarted.id).is_none());
}

#[tokio::test]
async fn rapid_reversal_keeps_admitted_native_input_private_and_rejects_stale_steering() {
    let (_tmp, d) = scratch_daemon();
    let t = tree(&d);
    let mut owner = Peer::new(&d, "tui", None).await;
    let (h, mut commands) = crate::agent::Handle::stub_live_writer();
    install_handle(&d, t.worker.id.clone(), h);
    d.reg
        .set_lifecycle(&t.worker.id, &Lifecycle::Running)
        .unwrap();
    d.reg.set_status(&t.worker.id, RunStatus::Thinking).unwrap();
    d.reg.apply_live_event(
        &t.worker.id,
        &AgentEvent::Queue(vec![QueuedMessage {
            text: "earlier shared input".into(),
            follow_up: false,
            origin: Some(Origin::Human),
        }]),
    );
    for epoch in [0, 2] {
        let taken: TransferReceipt = owner
            .result(rpc_method::PROJECT_TAKE_QUIET, json!(t.take(epoch, None)))
            .await;
        assert_eq!(taken.disposition, TransferDisposition::Applied);
        owner
            .refusal(
                rpc_method::AGENTS_SEND,
                json!({"id":t.worker.id,"text":"stale","authority":t.fence(epoch)}),
            )
            .await;
        let handed: TransferReceipt = owner
            .result(rpc_method::PROJECT_HANDBACK_LIVE, json!(t.quiet(epoch + 1)))
            .await;
        assert_eq!(handed.disposition, TransferDisposition::Applied);
        assert_eq!(handed.authority.revision, epoch + 2);
        assert!(d.reg.protected_work(&t.worker.id).unwrap());
        assert!(commands.try_recv().is_err());
    }
    settle(
        &d.reg,
        &t.worker,
        1,
        TurnStatus::Done,
        "private after two handbacks",
    );
    assert!(
        d.reg
            .result_visible(&t.worker.id, true, Some(&t.root.id))
            .unwrap()
            .is_none()
    );
    assert_eq!(
        d.reg.result(&t.worker.id, true).unwrap().unwrap().text,
        "private after two handbacks"
    );
}

#[tokio::test]
async fn attempted_notice_is_not_archived_even_with_a_previously_exact_review() {
    let (_tmp, d) = scratch_daemon();
    let t = tree(&d);
    let mut owner = Peer::new(&d, "tui", None).await;
    let _: TransferReceipt = owner
        .result(rpc_method::PROJECT_TAKE_QUIET, json!(t.take(0, None)))
        .await;
    let receipt = d.reg.seed_historical_handback(&t.handback(1, None));
    let note = d.reg.queued_returns().unwrap().remove(0);
    let input = TakeArchiveParams {
        take: t.take(2, None),
        expected_notice_ids: vec![receipt.operation_id.clone()],
        expected_request_ids: vec![],
    };
    assert!(d.reg.begin_return_note(&note).unwrap());
    let rejected: TransferReceipt = owner
        .result(rpc_method::PROJECT_TAKE_ARCHIVE, json!(input))
        .await;
    assert!(matches!(
        rejected.disposition,
        TransferDisposition::Refused { .. }
    ));
    assert_eq!(rejected.authority.handler, ProjectHandler::Director);
    d.reg.finish_return_note(&note, false).unwrap();
    let status = d
        .reg
        .authority_status(&t.lead.id, Some(&receipt.operation_id))
        .unwrap();
    assert_eq!(
        status.receipt.unwrap().note_status,
        Some(ReturnNoteStatus::Unconfirmed)
    );
    assert!(status.queued_notice_ids.is_empty());
}

#[tokio::test]
async fn archive_take_requires_the_exact_unattempted_notice_set() {
    let (_tmp, d) = scratch_daemon();
    let t = tree(&d);
    let mut owner = Peer::new(&d, "tui", None).await;
    let mut root = Peer::new(&d, "mcp", Some(&t.root.id)).await;
    for n in 1..=2 {
        let q = question(&format!("decision-{n}"), &t.worker.id, n);
        d.reg.open_request(&q, 1).unwrap();
        assert!(d.reg.claim_request_answer(&q.id).unwrap());
        d.reg
            .finish_request_answer_with_outcome(
                &q.id,
                true,
                Some(&ConfirmedOutcome {
                    request_id: q.id.clone(),
                    agent_id: t.worker.id.clone(),
                    text: "confirmed once".into(),
                }),
            )
            .unwrap();
    }
    let info: ProjectAuthorityResult = owner
        .result(rpc_method::PROJECT_AUTHORITY, json!({"leadId":t.lead.id}))
        .await;
    assert_eq!(info.queued_notice_ids.len(), 2);
    let init = TakeArchiveParams {
        take: t.take(0, None),
        expected_notice_ids: info.queued_notice_ids.clone(),
        expected_request_ids: Vec::new(),
    };
    let method = rpc_method::PROJECT_TAKE_ARCHIVE;
    root.refusal(method, json!(init)).await;
    for count in 0..2 {
        let partial = TakeArchiveParams {
            take: t.take(0, None),
            expected_notice_ids: info.queued_notice_ids[..count].to_vec(),
            expected_request_ids: Vec::new(),
        };
        let refused: TransferReceipt = owner.result(method, json!(partial)).await;
        assert!(matches!(
            refused.disposition,
            TransferDisposition::Refused { .. }
        ));
    }
    let first = question("first-open", &t.worker.id, 3);
    d.reg.open_request(&first, 1).unwrap();
    let reviewed = TakeArchiveParams {
        take: t.take(0, Some(&first.id)),
        expected_request_ids: vec![first.id.clone()],
        ..init.clone()
    };
    let late = question("later-open", &t.lead.id, 4);
    d.reg.open_request(&late, 1).unwrap();
    let refused: TransferReceipt = owner.result(method, json!(reviewed)).await;
    assert!(
        matches!(refused.disposition,TransferDisposition::Refused{reason} if reason.contains("requests changed"))
    );
    for req in [first, late] {
        d.reg
            .close_request(&req.id, demi_protocol::interaction::CloseOutcome::Cancelled)
            .unwrap();
    }
    let queued = d.reg.queued_returns().unwrap();
    assert_eq!(queued.len(), 2);
    let applied: TransferReceipt = owner.result(method, json!(init)).await;
    assert_eq!(applied.disposition, TransferDisposition::Applied);
    assert!(applied.note_status.is_none());
    assert!(d.reg.queued_returns().unwrap().is_empty());
    for note in queued {
        assert!(!d.reg.begin_return_note(&note).unwrap());
    }
    let same: TransferReceipt = owner.result(method, json!(init)).await;
    assert_eq!(same, applied);
    assert!(d.existing_handle(&t.root.id).is_none());
}
