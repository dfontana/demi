//! A send's `started` receipt is the start of its run: the row reports it
//! (status, admission, push busy-ness) before the receipt's caller is
//! answered, and the run's settlement or the process exit ends it.
use super::super::*;
use super::*;
use crate::daemon::test_support::{daemon, director_record, record};
use demi_adapters::driver::Harness;
use serde_json::{Value, json};

fn actor(dir: &std::path::Path) -> Actor {
    actor_for(dir, director_record("receipt-gap".into()))
}

fn actor_for(dir: &std::path::Path, mut rec: AgentRecord) -> Actor {
    let mut d = daemon(dir);
    Arc::get_mut(&mut d).unwrap().cfg.limits =
        Arc::new(crate::config::LiveLimits::fixed(crate::config::Limits {
            max_running: std::num::NonZeroU32::new(1).unwrap(),
            ..crate::config::Limits::default()
        }));
    rec.lifecycle = Lifecycle::Running;
    d.reg.insert_agent(&rec).unwrap();
    let mut actor = Actor::new(d, rec.id, Arc::default());
    actor.status = RunStatus::Idle;
    actor.notification_restored.store(true, Ordering::Relaxed);
    actor
}

/// An idle worker with the real Pi driver, fed records as the actor journal would.
fn pi_worker(dir: &std::path::Path) -> Actor {
    let mut a = actor_for(dir, record("worker".into()));
    let harness = demi_adapters::pi::PiHarness {
        command: vec!["unused".into()],
        data: dir.to_path_buf(),
    };
    a.launch = 1;
    a.codec = Some(harness.driver(a.id.clone(), 1, dir.to_path_buf()));
    a.d.reg.insert_launch(&a.id, 1).unwrap();
    a.d.reg.set_status(&a.id, RunStatus::Idle).unwrap();
    a
}

async fn feed(a: &mut Actor, seq: u64, dir: Dir, value: Value) {
    let r = Record {
        seq,
        dir,
        at: Timestamp(seq),
        body: serde_json::to_vec(&value).unwrap(),
    };
    if dir == Dir::In {
        a.reduce_input(&r, None);
    } else {
        a.on_record(r).await;
    }
}

async fn prompt(a: &mut Actor, seq: u64) {
    let line = json!({"type":"prompt","id":"d1","message":"go"});
    feed(a, seq, Dir::In, line).await;
}

#[tokio::test]
async fn settlement_without_status_still_invalidates_the_worker_row_after_commit() {
    let temp = tempfile::tempdir().unwrap();
    let mut a = pi_worker(temp.path());
    let settled = json!({"type":"agent_settled","aborted":false});
    // A second outcome at the already-published Idle state exercises the
    // driver's status deduplication independently of the durable settlement.
    feed(&mut a, 1, Dir::Out, settled.clone()).await;
    let mut notes = a.d.bus.subscribe();
    feed(&mut a, 2, Dir::Out, settled).await;
    assert_eq!(a.d.reg.result(&a.id, false).unwrap().unwrap().turn, 2);
    assert!(matches!(notes.try_recv(), Ok(Notification::Row(row)) if row.id == a.id));
    assert!(matches!(
        notes.try_recv(),
        Err(tokio::sync::broadcast::error::TryRecvError::Empty)
    ));
}

fn row_status(a: &Actor) -> RunStatus {
    a.d.reg.agent(&a.id).unwrap().unwrap().run_status
}

/// Push busy-ness short of the test's missing harness transport.
fn harness_busy(a: &Actor) -> bool {
    a.awaiting_input || a.codec.as_ref().is_some_and(|c| c.is_busy())
}

fn receipt(disposition: &str) -> Value {
    json!({"type":"response","command":"prompt","id":"d1","success":true,"data":{"disposition":disposition}})
}

#[tokio::test]
async fn a_started_receipt_marks_the_row_running_until_the_run_settles() {
    let temp = tempfile::tempdir().unwrap();
    let mut a = pi_worker(temp.path());
    let (reply, mut rx) = oneshot::channel();
    a.receipts.controls.insert(
        "d1".into(),
        PendingControl::Prompt {
            reply: Some(reply),
            disposition: Disposition::Sent,
        },
    );
    a.awaiting_input = true;
    prompt(&mut a, 1).await;
    assert_eq!(row_status(&a), RunStatus::Idle, "written, not yet accepted");
    assert!(harness_busy(&a));
    feed(&mut a, 2, Dir::Out, receipt("started")).await;
    assert_eq!(rx.try_recv().unwrap(), Ok(Disposition::Sent));
    assert_eq!(a.status, RunStatus::Thinking);
    assert_eq!(row_status(&a), RunStatus::Thinking);
    assert!(!a.d.capacity(None).unwrap(), "a started run holds its slot");
    assert!(harness_busy(&a));
    assert!(!a.runtime().ready_for_new_turn());
    feed(&mut a, 3, Dir::Out, json!({"type":"agent_start"})).await;
    assert_eq!(row_status(&a), RunStatus::Thinking);
    let settled = json!({"type":"agent_settled","aborted":false});
    feed(&mut a, 4, Dir::Out, settled).await;
    assert_eq!(row_status(&a), RunStatus::Idle);
    assert!(a.d.capacity(None).unwrap());
    assert!(!harness_busy(&a));
}

#[tokio::test]
async fn an_interrupt_before_agent_start_returns_the_row_to_idle() {
    let temp = tempfile::tempdir().unwrap();
    let mut a = pi_worker(temp.path());
    prompt(&mut a, 1).await;
    feed(&mut a, 2, Dir::Out, receipt("started")).await;
    assert_eq!(row_status(&a), RunStatus::Thinking);
    // Pi settles a run aborted while its before_agent_start handlers ran.
    let aborted = json!({"type":"agent_settled","aborted":true});
    feed(&mut a, 3, Dir::Out, aborted).await;
    assert_eq!(row_status(&a), RunStatus::Idle);
    assert!(!harness_busy(&a));
}

#[tokio::test]
async fn handled_and_refused_prompts_leave_the_row_idle_and_not_busy() {
    let refused =
        json!({"type":"response","command":"prompt","id":"d1","success":false,"error":"no"});
    for response in [receipt("handled"), refused] {
        let temp = tempfile::tempdir().unwrap();
        let mut a = pi_worker(temp.path());
        prompt(&mut a, 1).await;
        feed(&mut a, 2, Dir::Out, response.clone()).await;
        assert_eq!(row_status(&a), RunStatus::Idle, "{response}");
        assert!(!harness_busy(&a), "{response}");
    }
}

#[path = "push_regressions.rs"]
mod regressions;

#[path = "state_tests.rs"]
mod state_tests;
