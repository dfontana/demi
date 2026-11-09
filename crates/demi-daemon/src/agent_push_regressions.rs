//! Feed real Pi driver records through Actor::on_record, including the same
//! private busy telemetry/row publication as a shim read. No live harness.
use super::*;
use demi_adapters::driver::Harness;
use demi_protocol::delivery::TurnStatus;
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

fn with_push(dir: &Path, extra: &str) -> (Actor, PathBuf, mpsc::UnboundedReceiver<Cmd>) {
    let mut a = actor(dir);
    let program = dir.join("fake-curl");
    let log = dir.join("curl.jsonl");
    std::fs::write(&program, format!("#!/usr/bin/python3\nimport sys,json,os,time\nsys.stdin.read()\nwith open({},'a') as f:\n f.write(json.dumps({{'args':sys.argv[1:],'pid':os.getpid()}})+'\\n')\n{extra}\nsys.stdout.write('200')\n", serde_json::to_string(&log).unwrap())).unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
    let d = Arc::get_mut(&mut a.d).unwrap();
    d.cfg.ntfy = Some(
        serde_json::from_value(json!({"server_url":"https://ntfy.sh","topic":"test_only"}))
            .unwrap(),
    );
    d.push = Arc::new(crate::push::PushService::testing(
        program.to_string_lossy().into_owned(),
    ));
    let harness = demi_adapters::pi::PiHarness {
        command: vec!["unused".into()],
        data: dir.to_path_buf(),
    };
    a.launch = 1;
    a.codec = Some(harness.driver(a.id.clone(), 1, dir.to_path_buf()));
    a.d.reg.insert_launch(&a.id, 1).unwrap();
    let (tx, rx) = mpsc::unbounded_channel();
    crate::daemon::history_tests::install_handle(
        &a.d,
        a.id.clone(),
        Handle {
            tx,
            ring: a.ring.clone(),
            notification_busy: a.notification_busy.clone(),
            notification_restored: a.notification_restored.clone(),
        },
    );
    (a, log, rx)
}

async fn feed(a: &mut Actor, seq: u64, value: Value) {
    a.notification_busy.store(true, Ordering::Relaxed);
    a.on_record(Record {
        seq,
        dir: Dir::Out,
        at: Timestamp(seq),
        body: serde_json::to_vec(&value).unwrap(),
    })
    .await;
    a.notification_busy.store(false, Ordering::Relaxed);
    a.d.push.check(&a.d, std::time::Instant::now());
}

fn count(log: &Path) -> usize {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .count()
}

async fn wait_count(log: &Path, expected: usize) {
    for _ in 0..200 {
        let got = count(log);
        assert!(
            got <= expected,
            "unexpected duplicate push: {got} > {expected}"
        );
        if got == expected {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("expected {expected} curl invocations; got {}", count(log));
}

fn select(id: &str) -> Value {
    json!({"type":"extension_ui_request","id":id,"method":"select","title":"Private question","options":["yes","no"]})
}

#[tokio::test]
async fn ntfy_actor_retry_failure_sends_once_then_a_question_still_notifies() {
    let temp = tempfile::tempdir().unwrap();
    let (mut a, log, _rx) = with_push(temp.path(), "");
    a.d.push.start(&a.d, std::time::Instant::now());
    feed(&mut a, 1, json!({"type":"agent_start"})).await;
    feed(&mut a, 2, json!({"type":"auto_retry_start","attempt":1,"maxAttempts":1,"delayMs":1,"errorMessage":"network error"})).await;
    feed(
        &mut a,
        3,
        json!({"type":"auto_retry_end","success":false,"attempt":1,"finalError":"network error"}),
    )
    .await;
    wait_count(&log, 1).await;
    feed(&mut a, 4, json!({"type":"agent_settled","aborted":false})).await;
    assert_eq!(a.d.reg.result(&a.id, false).unwrap().unwrap().turn, 1);
    for _ in 0..5 {
        a.d.push.check(&a.d, std::time::Instant::now());
    }
    feed(&mut a, 5, select("new-question-after-error")).await;
    wait_count(&log, 2).await;
    a.d.push.shutdown().await;
    let rows = std::fs::read_to_string(log).unwrap();
    assert_eq!(
        rows.lines().count(),
        2,
        "retry failure and final settlement are the same error"
    );
    assert!(rows.contains("Title: Director error"));
    assert!(rows.contains("Title: Director needs input"));
}

#[tokio::test]
async fn ntfy_actor_usage_rows_cannot_repeat_settled_alert_without_new_work() {
    let temp = tempfile::tempdir().unwrap();
    let (mut a, log, _rx) = with_push(temp.path(), "");
    a.d.push.start(&a.d, std::time::Instant::now());
    feed(&mut a, 1, json!({"type":"agent_start"})).await;
    feed(&mut a, 2, json!({"type":"agent_settled","aborted":false})).await;
    a.d.push
        .check(&a.d, std::time::Instant::now() + Duration::from_secs(3));
    wait_count(&log, 1).await;
    for seq in 3..7 {
        feed(&mut a, seq, json!({"id":format!("stats-{seq}"),"type":"response","command":"get_session_stats","success":true,"data":{
            "tokens":{"input":10,"output":2,"cacheRead":0,"cacheWrite":0},"cost":0.001,
            "contextUsage":{"tokens":12,"contextWindow":1000,"percent":1.2}
        }})).await;
        a.d.push
            .check(&a.d, std::time::Instant::now() + Duration::from_secs(3));
    }
    assert!(
        a.d.reg.agent(&a.id).unwrap().unwrap().usage.is_some(),
        "real driver emitted Usage rows"
    );
    a.d.push.shutdown().await;
    assert_eq!(
        count(&log),
        1,
        "passive shim stats/receipt activity must not re-arm completion"
    );
}

#[tokio::test]
async fn ntfy_actor_restore_replay_and_rename_seed_a_silent_final_baseline() {
    let temp = tempfile::tempdir().unwrap();
    let (mut a, log, _rx) = with_push(temp.path(), "");
    let record = a.record().unwrap();
    a.d.reg
        .settle(
            &record,
            1,
            3,
            Timestamp(3),
            demi_adapters::driver::Settlement {
                status: TurnStatus::Error,
                text: "old failure".into(),
                error: Some("old failure".into()),
                usage: None,
            },
        )
        .unwrap();
    a.replay_until = 4;
    a.notification_restored.store(false, Ordering::Relaxed);
    a.d.push.start(&a.d, std::time::Instant::now());
    feed(&mut a, 1, json!({"type":"agent_start"})).await;
    feed(
        &mut a,
        2,
        json!({"type":"auto_retry_end","success":false,"attempt":1,"finalError":"old failure"}),
    )
    .await;
    feed(&mut a, 3, json!({"type":"agent_settled","aborted":false})).await;
    feed(&mut a, 4, select("old-question")).await;
    assert!(a.caught_up());
    assert!(
        !log.exists(),
        "historical rows may not push while restore is pending"
    );
    a.notification_restored.store(true, Ordering::Relaxed);
    a.d.push.check(&a.d, std::time::Instant::now());
    a.d.reg.configure_director_name(Some("Demi")).unwrap();
    a.d.publish_row(&a.id);
    a.d.push
        .check(&a.d, std::time::Instant::now() + Duration::from_secs(10));
    assert!(
        !log.exists(),
        "old error/question and rename are not new attention"
    );
    feed(&mut a, 5, select("fresh-question")).await;
    wait_count(&log, 1).await;
    a.d.push.shutdown().await;
    let rows = std::fs::read_to_string(log).unwrap();
    assert_eq!(rows.lines().count(), 1);
    assert!(rows.contains("Title: Director needs input"));
}

#[tokio::test]
async fn ntfy_actor_startup_passive_receipts_do_not_announce_an_old_success() {
    let temp = tempfile::tempdir().unwrap();
    let (mut a, log, _rx) = with_push(temp.path(), "");
    let record = a.record().unwrap();
    a.d.reg
        .settle(
            &record,
            1,
            1,
            Timestamp(1),
            demi_adapters::driver::Settlement {
                status: TurnStatus::Done,
                text: "old success".into(),
                error: None,
                usage: None,
            },
        )
        .unwrap();
    a.notification_restored.store(false, Ordering::Relaxed);
    a.d.push.start(&a.d, std::time::Instant::now());
    // Restore has finished but a passive stats/control receipt is still in
    // flight. The baseline must nevertheless consume the old idle ticket.
    a.notification_restored.store(true, Ordering::Relaxed);
    a.d.push.check(&a.d, std::time::Instant::now());
    a.notification_busy.store(false, Ordering::Relaxed);
    a.d.publish_row(&a.id);
    a.d.push
        .check(&a.d, std::time::Instant::now() + Duration::from_secs(10));
    assert!(!log.exists());
    feed(&mut a, 2, json!({"type":"agent_start"})).await;
    feed(&mut a, 3, json!({"type":"agent_settled","aborted":false})).await;
    a.d.push
        .check(&a.d, std::time::Instant::now() + Duration::from_secs(3));
    wait_count(&log, 1).await;
    a.d.push.shutdown().await;
    assert_eq!(
        count(&log),
        1,
        "new work still notifies after a silent startup"
    );
}

#[tokio::test]
async fn ntfy_fresh_root_attention_is_immediate_while_an_unrelated_actor_replays() {
    // Startup with slow workers, live records before daemon-start completion,
    // and a later lazy worker restore must all preserve fresh root attention.
    for start_phase in 0..3 {
        let temp = tempfile::tempdir().unwrap();
        let (mut a, log, _rx) = with_push(temp.path(), "");
        if start_phase == 2 {
            a.d.push.start(&a.d, std::time::Instant::now());
        }
        let mut worker = crate::daemon::history_tests::record("slow-replay-worker".into());
        worker.lifecycle = Lifecycle::Running;
        worker.run_status = RunStatus::Thinking;
        a.d.reg.insert_agent(&worker).unwrap();
        let restored = Arc::new(AtomicBool::new(false));
        let (tx, _worker_rx) = mpsc::unbounded_channel();
        crate::daemon::history_tests::install_handle(
            &a.d,
            worker.id.clone(),
            Handle {
                tx,
                ring: Arc::new(Mutex::new(Ring::default())),
                notification_busy: Arc::new(AtomicBool::new(true)),
                notification_restored: restored.clone(),
            },
        );
        if start_phase != 2 {
            a.notification_restored.store(false, Ordering::Relaxed);
        }
        if start_phase == 0 {
            a.d.push.start(&a.d, std::time::Instant::now());
        }
        assert_eq!(
            a.replay_until, 0,
            "the root's next records are live, not historical"
        );
        feed(&mut a, 1, json!({"type":"agent_start"})).await;
        feed(&mut a, 2, json!({"type":"extension_error","event":"tool_call","extensionPath":"/fake","error":"fresh live error"})).await;
        feed(&mut a, 3, select("fresh-live-question")).await;
        if start_phase == 1 {
            assert_eq!(
                count(&log),
                0,
                "delivery waits for daemon startup, not live-event recording"
            );
            a.d.push.start(&a.d, std::time::Instant::now());
            a.d.push.check(&a.d, std::time::Instant::now());
        }
        wait_count(&log, 2).await; // Must not wait for the unrelated worker.
        assert!(!restored.load(Ordering::Relaxed));
        restored.store(true, Ordering::Relaxed);
        for _ in 0..5 {
            a.d.push.check(&a.d, std::time::Instant::now());
        }
        feed(&mut a, 4, select("later-question")).await;
        wait_count(&log, 3).await;
        a.d.push.shutdown().await;
        let rows = std::fs::read_to_string(log).unwrap();
        assert_eq!(rows.matches("Title: Director error").count(), 1);
        assert_eq!(rows.matches("Title: Director needs input").count(), 2);
    }
}

#[tokio::test]
async fn ntfy_successful_compaction_neither_realerts_old_error_nor_consumes_next_run() {
    let temp = tempfile::tempdir().unwrap();
    let (mut a, log, _rx) = with_push(temp.path(), "");
    a.d.push.start(&a.d, std::time::Instant::now());
    feed(&mut a, 1, json!({"type":"agent_start"})).await;
    feed(
        &mut a,
        2,
        json!({"type":"auto_retry_end","success":false,"finalError":"old failure"}),
    )
    .await;
    feed(&mut a, 3, json!({"type":"agent_settled","aborted":false})).await;
    wait_count(&log, 1).await;
    feed(
        &mut a,
        4,
        json!({"type":"compaction_start","reason":"manual"}),
    )
    .await;
    feed(
        &mut a,
        5,
        json!({"type":"compaction_end","result":{"summary":"successful compaction"}}),
    )
    .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        count(&log),
        1,
        "successful compaction must not re-key the previous failed result"
    );
    assert_eq!(a.d.reg.result(&a.id, false).unwrap().unwrap().turn, 1);
    feed(&mut a, 6, json!({"type":"agent_start"})).await;
    feed(
        &mut a,
        7,
        json!({"type":"auto_retry_end","success":false,"finalError":"fresh second-run failure"}),
    )
    .await;
    feed(&mut a, 8, json!({"type":"agent_settled","aborted":false})).await;
    wait_count(&log, 2).await;
    a.d.push.shutdown().await;
    assert_eq!(a.d.reg.result(&a.id, false).unwrap().unwrap().turn, 2);
    assert_eq!(
        std::fs::read_to_string(log)
            .unwrap()
            .matches("Title: Director error")
            .count(),
        2
    );
}

#[tokio::test]
async fn ntfy_shutdown_cancels_kills_and_reaps_inflight_curl_before_exit() {
    let temp = tempfile::tempdir().unwrap();
    let (mut a, log, _rx) = with_push(temp.path(), "time.sleep(60)");
    a.d.push.start(&a.d, std::time::Instant::now());
    feed(&mut a, 1, select("question")).await;
    wait_count(&log, 1).await;
    let row: Value = serde_json::from_str(
        std::fs::read_to_string(&log)
            .unwrap()
            .lines()
            .next()
            .unwrap(),
    )
    .unwrap();
    let pid = nix::unistd::Pid::from_raw(row["pid"].as_i64().unwrap() as i32);
    assert!(nix::sys::signal::kill(pid, None).is_ok());
    tokio::time::timeout(Duration::from_secs(2), a.d.push.shutdown())
        .await
        .unwrap();
    assert!(
        nix::sys::signal::kill(pid, None).is_err(),
        "shutdown must kill and reap before process::exit"
    );
    feed(&mut a, 2, select("after-shutdown")).await;
    tokio::task::yield_now().await;
    assert_eq!(count(&log), 1, "shutdown prevents new curl launches");
}
