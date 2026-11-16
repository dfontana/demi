//! Grouping state must not merge the process, connection, control or lease
//! cleanup boundaries: an attach handoff crosses all of them.
use super::*;
use demi_protocol::ids::RequestId;
use tokio::sync::oneshot::error::TryRecvError;

#[test]
fn grouped_state_defaults_match_the_original_empty_actor_fields() {
    let receipts = Receipts::default();
    assert!(receipts.delivery_receipts.is_empty());
    assert!(receipts.answer_receipts.is_empty());
    assert!(receipts.pending.is_empty());
    assert!(receipts.clearing.is_empty());
    assert!(receipts.pending_controls.is_empty());
    let attach = AttachState::default();
    assert!(attach.lease.is_none());
    assert!(attach.attach_replies.is_empty());
    assert!(!attach.attach_closed);
    assert!(!attach.awaiting_hydrate);
}

#[test]
fn grouped_state_reset_preserves_distinct_reply_and_cleanup_policies() {
    let mut receipts = Receipts::default();
    let (delivery, mut delivery_rx) = oneshot::channel();
    receipts
        .delivery_receipts
        .insert("delivery".into(), delivery);
    let (answer, mut answer_rx) = oneshot::channel();
    receipts.answer_receipts.insert(
        "answer".into(),
        AnswerReceipt {
            request_id: RequestId("request".into()),
            reply: answer,
        },
    );
    let mut clear_rxs = Vec::new();
    for requeue in [false, true] {
        let (reply, rx) = oneshot::channel();
        receipts.clearing.push_back(Clearing {
            reply: Some(reply),
            requeue,
        });
        clear_rxs.push(rx);
    }
    receipts.clearing.push_back(Clearing {
        reply: None,
        requeue: false,
    });
    let (control, mut control_rx) = oneshot::channel();
    receipts.pending_controls.insert(
        "control".into(),
        PendingControl::Prompt {
            reply: Some(control),
            disposition: Disposition::Queued,
        },
    );
    receipts.pending.extend([Some("answer".into()), None]);

    receipts.reset();
    receipts.reset();
    assert!(receipts.delivery_receipts.is_empty());
    assert!(matches!(delivery_rx.try_recv(), Err(TryRecvError::Closed)));
    assert!(receipts.answer_receipts.is_empty());
    assert_eq!(
        answer_rx.try_recv().unwrap(),
        Err("agent exited before answer receipt".into())
    );
    assert!(receipts.clearing.is_empty());
    for mut rx in clear_rxs {
        assert_eq!(rx.try_recv().unwrap(), Ok(Vec::new()));
    }
    assert_eq!(receipts.pending, [Some("answer".into()), None]);
    assert!(receipts.pending_controls.contains_key("control"));
    assert!(matches!(control_rx.try_recv(), Err(TryRecvError::Empty)));
}

#[test]
fn grouped_state_process_finish_retains_attach_and_later_control_cleanup() {
    let temp = tempfile::tempdir().unwrap();
    let mut a = actor(temp.path());
    a.notification_prompts.insert("in-flight".into());
    let lease = Lease {
        status: AttachStatus {
            lease_id: "handoff".into(),
            state: LeaseState::Releasing,
            zmx_session: "unused-test-zmx".into(),
            started_at: Timestamp(123),
            notice: None,
        },
        exit: temp.path().join("unused-exit"),
        force: true,
        since: Some("tail".into()),
    };
    a.attach.lease = Some(lease.clone());
    let (attach, mut attach_rx) = oneshot::channel();
    a.attach.attach_replies.push(attach);
    a.attach.attach_closed = true;
    a.attach.awaiting_hydrate = true;
    a.checking_idle = true;
    a.receipts.pending.push_back(Some("write".into()));
    let (control, mut control_rx) = oneshot::channel();
    a.receipts.pending_controls.insert(
        "control".into(),
        PendingControl::Prompt {
            reply: Some(control),
            disposition: Disposition::Sent,
        },
    );

    a.finish_launch();
    assert!(a.notification_prompts.is_empty());
    assert_eq!(a.receipts.pending, [Some("write".into())]);
    assert!(matches!(control_rx.try_recv(), Err(TryRecvError::Empty)));
    let retained = a.attach.lease.as_ref().unwrap();
    assert_eq!(
        serde_json::to_value(&retained.status).unwrap(),
        serde_json::to_value(&lease.status).unwrap()
    );
    assert_eq!(retained.since, lease.since);
    assert_eq!(retained.exit, lease.exit);
    assert_eq!(retained.force, lease.force);
    assert!(a.attach.attach_closed);
    assert!(a.attach.awaiting_hydrate);
    assert!(a.checking_idle);
    assert!(matches!(attach_rx.try_recv(), Err(TryRecvError::Empty)));

    a.fail_controls("original control failure");
    assert_eq!(
        control_rx.try_recv().unwrap(),
        Err("original control failure".into())
    );
    assert!(a.receipts.pending_controls.is_empty());
    assert!(matches!(attach_rx.try_recv(), Err(TryRecvError::Empty)));
    a.attach_failed("original handoff failure".into());
    assert_eq!(
        attach_rx.try_recv().unwrap().unwrap_err(),
        "original handoff failure"
    );
    assert!(a.attach.attach_replies.is_empty());
    let status = &a.attach.lease.as_ref().unwrap().status;
    assert_eq!(status.state, LeaseState::Failed);
    assert_eq!(status.notice.as_deref(), Some("original handoff failure"));
    assert!(a.attach.attach_closed);
    assert!(a.attach.awaiting_hydrate);
}

#[tokio::test]
async fn grouped_state_shim_refusals_keep_ordered_answer_and_delivery_correlation() {
    let temp = tempfile::tempdir().unwrap();
    let mut a = actor(temp.path());
    let (answer, mut answer_rx) = oneshot::channel();
    a.receipts.answer_receipts.insert(
        "answer".into(),
        AnswerReceipt {
            request_id: RequestId("request".into()),
            reply: answer,
        },
    );
    let (delivery, mut delivery_rx) = oneshot::channel();
    a.receipts
        .delivery_receipts
        .insert("delivery".into(), delivery);
    a.notification_prompts.insert("delivery".into());
    a.receipts
        .pending
        .extend([Some("answer".into()), Some("delivery".into()), None]);
    a.shim_msg(ShimMsg::Reply(json!({"ok": false}))).await;
    assert_eq!(
        answer_rx.try_recv().unwrap(),
        Err("shim refused answer write".into())
    );
    assert!(matches!(delivery_rx.try_recv(), Err(TryRecvError::Empty)));
    assert_eq!(a.receipts.pending, [Some("delivery".into()), None]);
    a.shim_msg(ShimMsg::Reply(json!({"ok": false}))).await;
    assert_eq!(
        delivery_rx.try_recv().unwrap(),
        Err("shim refused delivery write".into())
    );
    assert!(a.notification_prompts.is_empty());
    assert!(a.receipts.answer_receipts.is_empty());
    assert!(a.receipts.delivery_receipts.is_empty());
    a.shim_msg(ShimMsg::Reply(json!({"ok": true}))).await;
    assert!(a.receipts.pending.is_empty());
}
