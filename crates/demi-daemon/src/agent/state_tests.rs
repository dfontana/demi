//! Write acknowledgements affect only the matching request, and a written
//! delivery still waits for its own harness consumption receipt.
use super::*;
use crate::daemon::test_support::question;
use crate::registry::RequestState;
use tokio::sync::oneshot::error::TryRecvError;

#[tokio::test]
async fn answer_write_receipt_persists_only_the_correlated_claim() {
    let temp = tempfile::tempdir().unwrap();
    let mut a = actor(temp.path());
    let (delivery, mut delivery_rx) = oneshot::channel();
    a.receipts
        .delivery
        .insert("delivery".into(), delivery.into());
    for (native, success) in [("one", false), ("two", true)] {
        let request = question(native, &a.id, 1);
        a.d.reg.open_request(&request, 1).unwrap();
        assert!(a.d.reg.claim_request_answer(&request.id).unwrap());
        let (answer, mut answer_rx) = oneshot::channel();
        a.receipts.answers.insert(
            native.into(),
            AnswerReceipt {
                outcome: None,
                request_id: request.id.clone(),
                reply: answer,
            },
        );
        let result = if success {
            Ok(())
        } else {
            Err("broken pipe".into())
        };
        a.write_receipt(WriteTag::Answer(native.into()), result.clone());
        assert_eq!(answer_rx.try_recv().unwrap(), result);
        let expected = if success {
            RequestState::Answered
        } else {
            RequestState::Open
        };
        assert_eq!(a.d.reg.request(&request.id).unwrap().unwrap().1, expected);
        assert!(matches!(delivery_rx.try_recv(), Err(TryRecvError::Empty)));
    }
    a.write_receipt(WriteTag::Delivery("delivery".into()), Ok(()));
    assert!(matches!(delivery_rx.try_recv(), Err(TryRecvError::Empty)));
    a.write_receipt(
        WriteTag::Delivery("delivery".into()),
        Err("closed pipe".into()),
    );
    assert_eq!(delivery_rx.try_recv().unwrap(), Err("closed pipe".into()));
}
