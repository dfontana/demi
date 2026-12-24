//! Feed real Pi driver records through Actor::on_record, including the same
//! private busy telemetry/row publication as live stdout. No live harness.
use super::*;
use demi_adapters::driver::Harness;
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
    crate::daemon::test_support::install_handle(
        &a.d,
        a.id.clone(),
        Handle {
            tx,
            probes: mpsc::channel(1).0,
            ring: a.ring.clone(),
            notification_busy: a.notification_busy.clone(),
            notification_restored: a.notification_restored.clone(),
            delivery_hold: a.delivery_hold.clone(),
            rpc_live: Arc::default(),
            protection: a.protection.boundary.clone(),
            done: watch::channel(false).1,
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
async fn ntfy_fresh_root_attention_does_not_wait_for_an_unrelated_actor() {
    // Startup with slow workers, live records before daemon-start completion,
    // and later on-demand actors must all preserve fresh root attention.
    for start_phase in 0..3 {
        let temp = tempfile::tempdir().unwrap();
        let (mut a, log, _rx) = with_push(temp.path(), "");
        if start_phase == 2 {
            a.d.push.start(&a.d);
        }
        let mut worker = crate::daemon::test_support::record("slow-worker".into());
        worker.lifecycle = Lifecycle::Running;
        worker.run_status = RunStatus::Thinking;
        a.d.reg.insert_agent(&worker).unwrap();
        let restored = Arc::new(AtomicBool::new(false));
        let (tx, _worker_rx) = mpsc::unbounded_channel();
        crate::daemon::test_support::install_handle(
            &a.d,
            worker.id.clone(),
            Handle {
                tx,
                probes: mpsc::channel(1).0,
                ring: Arc::new(Mutex::new(Ring::default())),
                notification_busy: Arc::new(AtomicBool::new(true)),
                notification_restored: restored.clone(),
                delivery_hold: Arc::new(AtomicBool::new(false)),
                rpc_live: Arc::default(),
                protection: Arc::default(),
                done: watch::channel(false).1,
            },
        );
        if start_phase != 2 {
            a.notification_restored.store(false, Ordering::Relaxed);
        }
        if start_phase == 0 {
            a.d.push.start(&a.d);
        }
        feed(&mut a, 1, json!({"type":"agent_start"})).await;
        feed(&mut a, 2, json!({"type":"extension_error","event":"tool_call","extensionPath":"/fake","error":"fresh live error"})).await;
        feed(&mut a, 3, select("fresh-live-question")).await;
        if start_phase == 1 {
            assert_eq!(
                count(&log),
                0,
                "delivery waits for daemon startup, not live-event recording"
            );
            a.d.push.start(&a.d);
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
    a.d.push.start(&a.d);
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
