//! Grouping state must not merge the process, connection, control or lease
//! cleanup boundaries: an attach handoff crosses all of them.
use super::*;
use demi_protocol::ids::RequestId;
use serde_json::json;
use tokio::sync::oneshot::error::TryRecvError;

#[tokio::test]
async fn grouped_state_shim_refusals_keep_ordered_answer_and_delivery_correlation() {
    let temp = tempfile::tempdir().unwrap();
    let mut a = actor(temp.path());
    let (answer, mut answer_rx) = oneshot::channel();
    a.receipts.answers.insert(
        "answer".into(),
        AnswerReceipt {
            request_id: RequestId("request".into()),
            reply: answer,
        },
    );
    let (delivery, mut delivery_rx) = oneshot::channel();
    a.receipts.delivery.insert("delivery".into(), delivery);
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
    assert!(a.receipts.answers.is_empty());
    assert!(a.receipts.delivery.is_empty());
    a.shim_msg(ShimMsg::Reply(json!({"ok": true}))).await;
    assert!(a.receipts.pending.is_empty());
}
