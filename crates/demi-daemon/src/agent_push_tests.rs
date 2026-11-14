//! Notification-only intent must bridge the observed receipt/start status gap
//! without changing public run status or admission (Q46).
use super::log::EmitMode;
use super::*;
use crate::daemon::history_tests::{daemon, record};
use demi_adapters::driver::PromptDisposition;

fn actor(dir: &std::path::Path) -> Actor {
    let d = daemon(dir);
    let mut rec = record("receipt-gap".into());
    rec.role = Role::Director;
    rec.spec.role = Role::Director;
    rec.lifecycle = Lifecycle::Running;
    d.reg.insert_agent(&rec).unwrap();
    Actor {
        d,
        id: rec.id,
        launch: 0,
        codec: None,
        conn: None,
        notification_busy: Arc::new(AtomicBool::new(true)),
        notification_restored: Arc::new(AtomicBool::new(true)),
        notification_prompts: HashSet::new(),
        transcript: Transcript::default(),
        cursor: None,
        last_seq: 0,
        last_at: None,
        replay_until: 0,
        ring: Arc::new(Mutex::new(Ring::default())),
        status: RunStatus::Idle,
        stopping: None,
        answer_receipts: HashMap::new(),
        want_stats: false,
        stats_at: None,
        pending: VecDeque::new(),
        tick_for: None,
        lease: None,
        attach_replies: Vec::new(),
        attach_closed: false,
        awaiting_input: false,
        awaiting_hydrate: false,
        checking_idle: false,
        probe_state: false,
        idle_since: None,
        removed: false,
        want_diffstat: false,
        stale_note: None,
        clearing: VecDeque::new(),
        delivery_receipts: HashMap::new(),
        pending_controls: HashMap::new(),
        commands: None,
    }
}

#[tokio::test]
async fn ntfy_started_receipts_stay_pending_until_real_run_events_not_public_idle() {
    let temp = tempfile::tempdir().unwrap();
    let mut a = actor(temp.path());
    for (id, disposition) in [
        ("started", PromptDisposition::Started),
        ("queued", PromptDisposition::Queued),
    ] {
        a.notification_prompts.insert(id.into());
        a.control_response(id.into(), Ok(ControlResponse::Prompt(disposition)))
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
        Ok(ControlResponse::Prompt(PromptDisposition::Started)),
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
        Ok(ControlResponse::Prompt(PromptDisposition::Handled)),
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

#[path = "agent_push_regressions.rs"]
mod regressions;
