//! Notification-only intent must bridge the observed receipt/start status gap
//! without changing public run status or admission (Q46).
use super::super::*;
use super::*;
use crate::daemon::test_support::{daemon, director_record};
use demi_adapters::driver::ControlResponse;

fn actor(dir: &std::path::Path) -> Actor {
    let d = daemon(dir);
    let mut rec = director_record("receipt-gap".into());
    rec.lifecycle = Lifecycle::Running;
    d.reg.insert_agent(&rec).unwrap();
    let mut actor = Actor::new(d, rec.id, Arc::default());
    actor.status = RunStatus::Idle;
    actor.notification_restored.store(true, Ordering::Relaxed);
    actor
}

#[tokio::test]
async fn ntfy_started_receipts_stay_pending_until_real_run_events_not_public_idle() {
    let temp = tempfile::tempdir().unwrap();
    let mut a = actor(temp.path());
    for (id, handled) in [("started", false), ("queued", false)] {
        a.notification_prompts.insert(id.into());
        a.control_response(id.into(), Ok(ControlResponse::Prompt { handled }))
            .await;
        assert!(a.notification_prompts.contains(id));
        assert_eq!(a.status, RunStatus::Idle);
        assert_eq!(
            a.d.reg.agent(&a.id).unwrap().unwrap().run_status,
            RunStatus::Idle
        );
    }
    a.emit(
        Cursor {
            launch: 1,
            seq: 1,
            idx: 0,
        },
        Timestamp(1),
        AgentEvent::Status {
            status: RunStatus::Thinking,
            detail: None,
        },
        EmitMode::Replay,
    );
    assert!(
        a.notification_prompts.is_empty(),
        "actual run event resolves notification-only intent"
    );
    // A delayed started receipt must not re-create intent after that run.
    a.control_response(
        "started".into(),
        Ok(ControlResponse::Prompt { handled: false }),
    )
    .await;
    assert!(a.notification_prompts.is_empty());
}

#[tokio::test]
async fn ntfy_handled_and_refused_prompts_do_not_strand_idle_notifications() {
    let temp = tempfile::tempdir().unwrap();
    let mut a = actor(temp.path());
    a.notification_prompts
        .extend(["handled".into(), "refused".into(), "other".into()]);
    a.control_response(
        "handled".into(),
        Ok(ControlResponse::Prompt { handled: true }),
    )
    .await;
    assert!(!a.notification_prompts.contains("handled"));
    assert!(a.notification_prompts.contains("other"));
    a.control_response("refused".into(), Err("prompt refused".into()))
        .await;
    assert!(!a.notification_prompts.contains("refused"));
    assert!(a.notification_prompts.contains("other"));
    a.finish_launch();
    assert!(
        a.notification_prompts.is_empty(),
        "process exit resolves all notification intent"
    );
}

#[path = "push_regressions.rs"]
mod regressions;

#[path = "state_tests.rs"]
mod state_tests;
