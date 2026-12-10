use super::*;
use crate::daemon::test_support::{daemon, director_record, question, record, settle};
use crate::registry::AgentRecord;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

impl Ntfy {
    /// [`Ntfy::publish_cancellable`] with a cancel channel that never fires.
    async fn publish(
        &self,
        program: &str,
        alert: Alert,
        name: &str,
        timeout: Duration,
    ) -> Result<()> {
        let (_keep_alive, cancel) = tokio::sync::watch::channel(false);
        self.publish_cancellable(program, alert, name, timeout, cancel)
            .await
    }
}

fn configured(dir: &Path) -> Arc<Daemon> {
    let mut d = daemon(dir);
    Arc::get_mut(&mut d).unwrap().cfg.ntfy =
        Some(Ntfy::parse("https://ntfy.sh", "test_only").unwrap());
    d
}

fn director_named(d: &Daemon, id: &str) -> AgentRecord {
    let mut a = director_record(id.into());
    a.lifecycle = Lifecycle::Running;
    d.reg.insert_agent(&a).unwrap();
    a
}

fn director(d: &Daemon) -> AgentRecord {
    director_named(d, "D")
}

fn snapshot_for(service: &PushService, d: &Daemon, director: &AgentId) -> Option<Alert> {
    let snapshot = service.condition(d, director).unwrap()?;
    service
        .state
        .lock()
        .unwrap()
        .roots
        .get(director)
        .and_then(|state| state.error(&snapshot))
        .map(|(alert, _)| alert)
        .or_else(|| (!snapshot.questions.is_empty()).then_some(Alert::Question))
        .or_else(|| snapshot.idle.then_some(Alert::Idle))
}

fn snapshot(service: &PushService, d: &Daemon) -> Option<Alert> {
    let director = d
        .reg
        .agents()
        .unwrap()
        .into_iter()
        .find(|agent| agent.is_root_director())?;
    snapshot_for(service, d, &director.id)
}

#[test]
fn error_identity_follows_the_latched_launch_or_the_settled_turn() {
    use Alert::{Error, RateLimited};
    use ErrorKey::{Historical, Run};

    let temp = tempfile::tempdir().unwrap();
    let d = configured(temp.path());
    let mut snapshot = PushService::default()
        .condition(&d, &director(&d).id)
        .unwrap()
        .unwrap();
    let mut state = State {
        run_generation: 7,
        ..State::default()
    };
    let observed = state.run_key(3);
    state.latched_error = Some((RateLimited, observed));
    snapshot.error = Some(Error);
    snapshot.launch = 3;
    assert_eq!(state.error(&snapshot), Some((RateLimited, Run(observed))));
    state.latched_error = Some((Error, observed));
    snapshot.error = Some(RateLimited);
    assert_eq!(state.error(&snapshot), Some((RateLimited, Run(observed))));

    snapshot.launch = 4;
    state.latched_error = Some((RateLimited, observed));
    snapshot.error = Some(Error);
    assert_eq!(state.error(&snapshot), Some((Error, Run(state.run_key(4)))));
    // A transient notice without a current snapshot error keeps its observed identity.
    snapshot.error = None;
    assert_eq!(state.error(&snapshot), Some((RateLimited, Run(observed))));

    state.latched_error = None;
    state.completed_run = Some((12, observed));
    snapshot.persisted_error = true;
    snapshot.turn = 12;
    assert_eq!(state.error(&snapshot), Some((Error, Run(observed))));
    snapshot.turn = 13;
    assert_eq!(state.error(&snapshot), Some((Error, Historical(13))));
    snapshot.persisted_error = false;
    assert_eq!(state.error(&snapshot), None);
}

#[test]
fn ntfy_config_is_opt_in_preserves_desktop_defaults_and_validates_both_fields() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let read = |text: &str| {
        std::fs::write(&path, text).unwrap();
        crate::config::read_settings(&path)
    };
    assert!(crate::config::read_settings(&path).unwrap().ntfy.is_none());
    for text in ["", "[notify]\ndesktop=false", "[notify]\nbell=false"] {
        assert!(read(text).unwrap().ntfy.is_none());
    }
    let settings =
        read("[notify.ntfy]\nserver_url='https://ntfy.sh'\ntopic='Demi-test_1'").unwrap();
    let ntfy = settings.ntfy.unwrap();
    assert_eq!(ntfy.endpoint, "https://ntfy.sh/Demi-test_1");
    assert_eq!(ntfy.settled_active_grace, Duration::from_secs(90));
    assert!(ntfy.uses_settled_input());
    assert!(settings.notify.desktop && settings.notify.bell);
    let settings = read("[notify]\ndesktop=false\nbell=false\n[notify.ntfy]\nserver_url='http://localhost:8080/prefix/'\ntopic='test'").unwrap();
    assert!(!settings.notify.desktop && !settings.notify.bell);
    assert_eq!(
        settings.ntfy.unwrap().endpoint,
        "http://localhost:8080/prefix/test"
    );
    let base = "[notify.ntfy]\nserver_url='https://ntfy.sh'\ntopic='test'";
    let off = read(&format!("{base}\nsettled_active_grace_seconds=0"))
        .unwrap()
        .ntfy
        .unwrap();
    assert!(!off.uses_settled_input());
    assert_eq!(
        read(&format!("{base}\nsettled_active_grace_seconds=7"))
            .unwrap()
            .ntfy
            .unwrap()
            .settled_active_grace,
        Duration::from_secs(7)
    );
    for bad in ["-1", "1.5", "'90'"] {
        assert!(read(&format!("{base}\nsettled_active_grace_seconds={bad}")).is_err());
    }
    for text in [
        "[notify.ntfy]",
        "[notify.ntfy]\nserver_url='https://ntfy.sh'",
        "[notify.ntfy]\ntopic='test'",
        "[notify]\nntfy=false",
        "[notify]\nunknown=true",
        "[notify.ntfy]\nserver_url='https://ntfy.sh'\ntopic='test'\npriority='high'",
        "[notify.ntfy]\nserver_url='https://ntfy.sh'\ntopic='test'\nmarkdown=true",
    ] {
        assert!(read(text).is_err(), "accepted {text}");
    }
    for server in [
        "",
        "ntfy.sh",
        "file:///tmp/push",
        "ftp://ntfy.sh",
        "https://u:p@ntfy.sh",
        "https://ntfy.sh?a=b",
        "https://ntfy.sh/#topic",
        "https://ntfy.sh\nTitle: bad",
        " https://ntfy.sh",
        "https://ntfy.sh\\evil",
        "https://",
    ] {
        assert!(Ntfy::parse(server, "test").is_err(), "accepted {server:?}");
    }
    for topic in [
        "",
        "../secret",
        "a/b",
        "a?title=evil",
        "a#fragment",
        "a%2fb",
        "@file",
        "日本語",
        "a\r\nTitle: evil",
        &"a".repeat(65),
    ] {
        assert!(
            Ntfy::parse("https://ntfy.sh", topic).is_err(),
            "accepted {topic:?}"
        );
    }
    assert!(Ntfy::parse("https://ntfy.sh", &"a".repeat(64)).is_ok());
    // URL parser escapes path delimiters/globs; curl also disables globbing.
    assert_eq!(
        Ntfy::parse("https://example.org/a{b}/", "test")
            .unwrap()
            .endpoint,
        "https://example.org/a%7Bb%7D/test"
    );
}

/// The worker-status, busy-worker, worker-question and interrupt cases are
/// in demi-it push/mod.rs::ntfy_idle_waits_for_the_whole_tree_…; these are
/// the idle conditions that test does not reach.
#[test]
fn ntfy_queued_prompts_and_owed_results_are_work_in_progress() {
    let temp = tempfile::tempdir().unwrap();
    let d = configured(temp.path());
    let service = PushService::default();
    let a = director(&d);
    settle(&d.reg, &a, 1, TurnStatus::Done, "not sent to phone");
    assert_eq!(snapshot(&service, &d), Some(Alert::Idle));
    let mut worker = record("worker".into());
    worker.parent_id = Some(a.id.clone());
    worker.spec.parent_id = worker.parent_id.clone();
    worker.lifecycle = Lifecycle::Running;
    d.reg.insert_agent(&worker).unwrap();
    d.reg.apply_live_event(
        &worker.id,
        &AgentEvent::Queue(vec![demi_protocol::event::QueuedMessage {
            text: "waiting follow-up".into(),
            follow_up: true,
            origin: None,
        }]),
    );
    assert_eq!(snapshot(&service, &d), None, "a queued prompt is work");
    d.reg
        .apply_live_event(&worker.id, &AgentEvent::Queue(vec![]));
    // A result still owed to a parent is work, even while both rows say idle.
    settle(&d.reg, &worker, 1, TurnStatus::Done, "not sent to phone");
    assert_eq!(snapshot(&service, &d), None);
    let deliveries = d.reg.pending_deliveries().unwrap();
    d.reg
        .delivery_state(
            &deliveries.iter().map(|v| v.id.clone()).collect::<Vec<_>>(),
            crate::registry::DeliveryState::Delivered,
        )
        .unwrap();
    assert_eq!(snapshot(&service, &d), Some(Alert::Idle));
}

#[test]
fn ntfy_idle_uses_only_the_director_tree_and_matches_lifecycle_work_states() {
    let temp = tempfile::tempdir().unwrap();
    let d = configured(temp.path());
    let service = PushService::default();
    let director = director(&d);
    settle(&d.reg, &director, 1, TurnStatus::Done, "finished");

    let mut child = record("child".into());
    child.parent_id = Some(director.id.clone());
    child.spec.parent_id = child.parent_id.clone();
    child.lifecycle = Lifecycle::Running;
    d.reg.insert_agent(&child).unwrap();

    let mut grandchild = record("grandchild".into());
    grandchild.parent_id = Some(child.id.clone());
    grandchild.spec.parent_id = grandchild.parent_id.clone();
    grandchild.lifecycle = Lifecycle::Running;
    grandchild.run_status = RunStatus::Thinking;
    d.reg.insert_agent(&grandchild).unwrap();
    assert_eq!(snapshot(&service, &d), None, "deep active work blocks idle");

    // An unrelated human-parented worker is not part of this director's tree.
    let mut unrelated = record("unrelated".into());
    unrelated.lifecycle = Lifecycle::Running;
    unrelated.run_status = RunStatus::Thinking;
    d.reg.insert_agent(&unrelated).unwrap();
    d.reg.set_status(&grandchild.id, RunStatus::Idle).unwrap();
    assert_eq!(
        snapshot(&service, &d),
        Some(Alert::Idle),
        "the director tree is quiet even if a separate tree is active"
    );

    for status in [
        RunStatus::Starting,
        RunStatus::Thinking,
        RunStatus::Tool,
        RunStatus::WaitingInput,
        RunStatus::Compacting,
        RunStatus::Retrying,
        RunStatus::RateLimited,
        RunStatus::Error,
    ] {
        d.reg.set_lifecycle(&child.id, &Lifecycle::Running).unwrap();
        d.reg.set_status(&child.id, status).unwrap();
        assert_eq!(
            snapshot(&service, &d),
            None,
            "running {status:?} blocks idle"
        );
    }
    d.reg.set_status(&child.id, RunStatus::Idle).unwrap();

    // Queued/starting/attached are pending or owner-driven work even before a
    // harness status can say why. Terminal process states are not work alone.
    for lifecycle in [Lifecycle::Queued, Lifecycle::Starting, Lifecycle::Attached] {
        d.reg.set_lifecycle(&child.id, &lifecycle).unwrap();
        assert_eq!(snapshot(&service, &d), None, "{lifecycle:?} blocks idle");
    }
    for lifecycle in [
        Lifecycle::Parked { auto: None },
        Lifecycle::Stopped(StopReason::User),
        Lifecycle::Stopped(StopReason::RateLimited { resets_at: None }),
        Lifecycle::Exited,
        Lifecycle::Interrupted {
            reason: Some("test".into()),
        },
        Lifecycle::Failed {
            message: "test".into(),
        },
    ] {
        d.reg.set_lifecycle(&child.id, &lifecycle).unwrap();
        assert_eq!(
            snapshot(&service, &d),
            Some(Alert::Idle),
            "terminal child state is not active work: {lifecycle:?}"
        );
    }

    d.reg
        .set_lifecycle(&director.id, &Lifecycle::Stopped(StopReason::User))
        .unwrap();
    assert_eq!(
        snapshot(&service, &d),
        None,
        "a stopped director did not finish"
    );
}

#[test]
fn ntfy_peer_roots_keep_idle_work_and_debounce_independent() {
    let temp = tempfile::tempdir().unwrap();
    let d = configured(temp.path());
    let first = director_named(&d, "Demi");
    let second = director_named(&d, "Project");
    let mut active = record("project-worker".into());
    active.parent_id = Some(second.id.clone());
    active.spec.parent_id = active.parent_id.clone();
    active.lifecycle = Lifecycle::Running;
    active.run_status = RunStatus::Thinking;
    d.reg.insert_agent(&active).unwrap();
    settle(&d.reg, &first, 1, TurnStatus::Done, "first complete");
    settle(&d.reg, &second, 1, TurnStatus::Done, "second complete");

    let service = PushService::default();
    service.start(&d);
    assert_eq!(snapshot_for(&service, &d, &first.id), Some(Alert::Idle));
    assert_eq!(
        snapshot_for(&service, &d, &second.id),
        None,
        "work under another peer root does not block this root's idle"
    );

    // A new run in the first tree must not re-arm or delay the second root's
    // already-settled idle ticket.
    d.reg.set_status(&first.id, RunStatus::Thinking).unwrap();
    service.run_started(&d, &first.id, 1);
    assert!(!service.condition(&d, &first.id).unwrap().unwrap().idle);
    d.reg.set_status(&first.id, RunStatus::Idle).unwrap();
    settle(&d.reg, &first, 2, TurnStatus::Done, "first finished again");
    service.settled(&d, &first.id, 1);

    let now = Instant::now();
    let first_snapshot = service.condition(&d, &first.id).unwrap().unwrap();
    let second_snapshot = service.condition(&d, &second.id).unwrap().unwrap();
    {
        let mut state = service.state.lock().unwrap();
        assert_eq!(
            state
                .roots
                .get_mut(&first.id)
                .unwrap()
                .evaluate_idle(&first_snapshot, now),
            None,
            "the first root starts its own idle debounce"
        );
        assert_eq!(
            state
                .roots
                .get_mut(&first.id)
                .unwrap()
                .evaluate_idle(&first_snapshot, now + IDLE_SETTLE),
            Some(Alert::Idle)
        );
        assert_eq!(
            state
                .roots
                .get_mut(&second.id)
                .unwrap()
                .evaluate_idle(&second_snapshot, now + IDLE_SETTLE),
            None,
            "unrelated root idle remains deduped"
        );
    }
}

#[test]
fn ntfy_peer_roots_keep_attention_and_dedupe_independent() {
    let temp = tempfile::tempdir().unwrap();
    let d = configured(temp.path());
    let first = director_named(&d, "Demi");
    let second = director_named(&d, "Project");
    let mut worker = record("project-worker".into());
    worker.parent_id = Some(first.id.clone());
    worker.spec.parent_id = worker.parent_id.clone();
    d.reg.insert_agent(&worker).unwrap();
    settle(&d.reg, &first, 1, TurnStatus::Done, "first complete");
    settle(&d.reg, &second, 1, TurnStatus::Done, "second complete");

    let service = PushService::default();
    service.start(&d);
    d.reg
        .open_request(&question("first-question", &first.id, 1), 1)
        .unwrap();
    d.reg
        .open_request(&question("worker-question", &worker.id, 2), 1)
        .unwrap();
    service.observe(
        &d,
        &first.id,
        &AgentEvent::Status {
            status: RunStatus::Error,
            detail: None,
        },
    );
    service.observe(
        &d,
        &second.id,
        &AgentEvent::Status {
            status: RunStatus::Error,
            detail: None,
        },
    );

    let first_snapshot = service.condition(&d, &first.id).unwrap().unwrap();
    let second_snapshot = service.condition(&d, &second.id).unwrap().unwrap();
    let mut state = service.state.lock().unwrap();
    let first_state = state.roots.get_mut(&first.id).unwrap();
    assert_eq!(
        first_snapshot.questions,
        ["first-question"],
        "worker questions are routed through the root, not separate phone alerts"
    );
    assert_eq!(
        first_state.evaluate_attention(&first_snapshot),
        [Alert::Question, Alert::Error]
    );
    assert!(
        first_state.evaluate_attention(&first_snapshot).is_empty(),
        "same-root question and error transitions dedupe"
    );
    let second_state = state.roots.get_mut(&second.id).unwrap();
    assert_eq!(
        second_state.evaluate_attention(&second_snapshot),
        [Alert::Error],
        "the first root's question and dedupe keys do not leak into its peer"
    );
}

#[tokio::test]
async fn ntfy_early_live_tree_work_is_not_consumed_by_the_idle_baseline() {
    use demi_protocol::interaction::CloseOutcome;

    let temp = tempfile::tempdir().unwrap();
    let (program, log) = fake_curl(temp.path(), "");
    let mut d = configured(temp.path());
    Arc::get_mut(&mut d).unwrap().push = Arc::new(PushService::testing(program));
    let root = director(&d);
    let quiet_peer = director_named(&d, "Quiet peer");
    settle(&d.reg, &root, 1, TurnStatus::Done, "previous result");
    settle(&d.reg, &quiet_peer, 1, TurnStatus::Done, "historical idle");
    let child = |name: &str| {
        let mut child = record(name.into());
        child.parent_id = Some(root.id.clone());
        child.spec.parent_id = child.parent_id.clone();
        child.lifecycle = Lifecycle::Running;
        d.reg.insert_agent(&child).unwrap();
        child
    };
    let worker = child("live-worker");
    let slow = child("restoring-worker");
    let handle = d.handle(&slow.id).unwrap();
    assert!(!handle.notification_restored());

    // A restored descendant can start live work before the root takes its
    // baseline. It goes quiet again without changing the root's result turn.
    d.reg.set_status(&worker.id, RunStatus::Thinking).unwrap();
    d.push.run_started(&d, &worker.id, 1);
    d.reg.set_status(&worker.id, RunStatus::Idle).unwrap();
    let old = question("historical-question", &root.id, 1);
    let fresh = question("live-question", &root.id, 1);
    d.reg.open_request(&old, 1).unwrap();
    d.push.live_boundary(&d, &root.id);
    d.reg.open_request(&fresh, 1).unwrap();
    d.push.check(&d, Instant::now());
    assert!(
        d.push.tasks.lock().unwrap().is_empty(),
        "before service start"
    );
    d.push.start(&d);
    assert!(d.push.tasks.lock().unwrap().is_empty(), "start is silent");

    // Root attention does not wait for a descendant's restoration. Once the
    // questions close, that restoration is still required for tree idle.
    let now = Instant::now();
    d.push.check(&d, now);
    assert_eq!(d.push.tasks.lock().unwrap().len(), 1);
    for request in [&old, &fresh] {
        d.reg
            .close_request(&request.id, CloseOutcome::Answered)
            .unwrap();
    }
    d.push.check(&d, now + IDLE_SETTLE);
    d.push.check(&d, now + IDLE_SETTLE * 2);
    assert_eq!(d.push.tasks.lock().unwrap().len(), 1, "only root attention");
    let tasks = std::mem::take(&mut *d.push.tasks.lock().unwrap());
    for task in tasks {
        task.await.unwrap();
    }
    let rows = std::fs::read_to_string(&log).unwrap();
    assert_eq!(rows.lines().count(), 1);
    assert!(rows.contains("Title: Director needs input"));

    tokio::time::timeout(Duration::from_secs(2), async {
        while !handle.notification_restored() || handle.notification_busy() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("descendant actor finished restoring");
    assert_eq!(d.reg.result(&root.id, false).unwrap().unwrap().turn, 1);
    let now = Instant::now();
    for step in 0..5 {
        d.push.check(&d, now + IDLE_SETTLE * step);
    }
    let tasks = std::mem::take(&mut *d.push.tasks.lock().unwrap());
    for task in tasks {
        task.await.unwrap();
    }
    let rows = std::fs::read_to_string(&log).unwrap();
    assert_eq!(rows.lines().count(), 2, "one question and one idle: {rows}");
    assert_eq!(rows.matches("Title: Director settled").count(), 1);
    assert!(rows.contains(&format!("{}: {}", root.name, Alert::Idle.text())));
    d.push.shutdown().await;
}

#[tokio::test]
async fn ntfy_inflight_actor_telemetry_blocks_idle_without_changing_public_status() {
    let temp = tempfile::tempdir().unwrap();
    let d = configured(temp.path());
    let service = PushService::default();
    let a = director(&d);
    settle(&d.reg, &a, 1, TurnStatus::Done, "not sent to phone");
    assert_eq!(snapshot(&service, &d), Some(Alert::Idle));
    // Before the actor has handled its boot, the registry can already say
    // Idle. Its private telemetry must still block a global-idle claim.
    let handle = d.handle(&a.id).unwrap();
    assert!(handle.notification_busy());
    assert_eq!(snapshot(&service, &d), None);
    for _ in 0..100 {
        tokio::task::yield_now().await;
        if !handle.notification_busy() {
            break;
        }
    }
    assert!(!handle.notification_busy());
    assert_eq!(
        d.reg.agent(&a.id).unwrap().unwrap().run_status,
        RunStatus::Idle
    );
    assert_eq!(snapshot(&service, &d), Some(Alert::Idle));
}

fn secret_config_errors() -> [&'static str; 7] {
    [
        "[notify.ntfy]\nserver_url='https://PRIVATESECRET.example'\ntopic='PRIVATESECRET\n",
        "[notify.ntfy]\nserver_url='https://PRIVATESECRET.example\ntopic='test'\n",
        "[notify.ntfy]\nserver_url=['https://PRIVATESECRET.example']\ntopic='PRIVATESECRET'\n",
        "[notify.ntfy]\nserver_url='https://PRIVATESECRET.example'\ntopic=['PRIVATESECRET']\n",
        "[notify]\nntfy={server_url='https://PRIVATESECRET.example',topic=17}\n",
        // message(), not only Display's source snippet, quotes this value.
        "[notify]\ndesktop='PRIVATESECRET'\n[notify.ntfy]\nserver_url='https://ntfy.sh'\ntopic='test'\n",
        "[notify.ntfy]\nserver_url='https://ntfy.sh'\ntopic='test'\nPRIVATESECRET=true\n",
    ]
}

#[test]
fn ntfy_config_parse_errors_retain_location_but_never_echo_secret_values() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("config.toml");
    for text in secret_config_errors() {
        std::fs::write(&path, text).unwrap();
        let error = crate::config::read_settings(&path).unwrap_err();
        assert!(!error.contains("PRIVATESECRET"), "{error}");
        assert!(!error.contains("https://"), "{error}");
        assert_eq!(
            error.lines().count(),
            1,
            "source snippets must be omitted: {error}"
        );
        assert!(
            error.contains("line ") && error.contains(", column "),
            "{error}"
        );
        assert!(error.contains(&path.display().to_string()), "{error}");
    }
}

#[test]
fn ntfy_live_reload_logs_omit_secret_config_values() {
    const CHILD: &str = "DEMI_TEST_NTFY_CONFIG_RELOAD_CHILD";
    if std::env::var_os(CHILD).is_some() {
        for text in secret_config_errors() {
            let temp = tempfile::tempdir().unwrap();
            let path = temp.path().join("config.toml");
            std::fs::write(&path, "[limits]\nmax_running=2\n").unwrap();
            let live = crate::config::LiveLimits::watching(
                path.clone(),
                crate::config::read_settings(&path).unwrap().limits,
            );
            std::fs::write(&path, text).unwrap();
            assert_eq!(
                live.current().max_running.get(),
                2,
                "invalid edit must retain good limits"
            );
        }
        return;
    }
    // Capture the real reload eprintln in an isolated test process rather
    // than redirecting this process's global stderr while tests run in parallel.
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "push::tests::ntfy_live_reload_logs_omit_secret_config_values",
            "--nocapture",
        ])
        .env(CHILD, "1")
        .output()
        .unwrap();
    assert!(output.status.success());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert_eq!(
        stderr
            .matches("config reload kept the previous [limits]")
            .count(),
        secret_config_errors().len()
    );
    assert!(!stderr.contains("PRIVATESECRET"), "{stderr}");
    assert!(!stderr.contains("https://"), "{stderr}");
    assert!(
        stderr.contains("line ") && stderr.contains(", column "),
        "{stderr}"
    );
}

#[tokio::test]
async fn ntfy_real_curl_requires_http_2xx_and_never_follows_302() {
    use std::io::{BufRead, Read, Write};
    use std::net::TcpListener;
    let curl_on_path = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .any(|dir| dir.join("curl").is_file());
    if !curl_on_path || !Path::new("/usr/bin/python3").is_file() {
        eprintln!("skipping: needs curl on PATH and /usr/bin/python3");
        return;
    }

    let temp = tempfile::tempdir().unwrap();
    // Exec the real curl with proxy variables cleared only in this child:
    // localhost regression traffic must never reach an external proxy/server.
    let program = temp.path().join("real-curl-no-proxy");
    std::fs::write(&program, "#!/usr/bin/python3\nimport os,sys\nenv={k:v for k,v in os.environ.items() if not k.lower().endswith('_proxy')}\nenv['NO_PROXY']='*'\nos.execvpe('curl',['curl']+sys.argv[1:],env)\n").unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
    for status in [200, 204, 302, 404] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut requests = Vec::new();
            let mut last_request: Option<Instant> = None;
            while Instant::now() < deadline {
                if last_request.is_some_and(|at| at.elapsed() >= Duration::from_millis(250)) {
                    break;
                }
                let (mut stream, _) = match listener.accept() {
                    Ok(connection) => connection,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                        continue;
                    }
                    Err(error) => panic!("local HTTP accept: {error}"),
                };
                stream.set_nonblocking(false).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let mut input = std::io::BufReader::new(stream.try_clone().unwrap());
                let mut request = String::new();
                input.read_line(&mut request).unwrap();
                let mut content_length = 0;
                loop {
                    let mut line = String::new();
                    input.read_line(&mut line).unwrap();
                    if line == "\r\n" || line.is_empty() {
                        break;
                    }
                    if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        content_length = value.trim().parse::<usize>().unwrap();
                    }
                }
                assert!(content_length <= 4096);
                let mut body = vec![0; content_length];
                input.read_exact(&mut body).unwrap();
                let redirected = request.contains(" /redirected ");
                let code = if redirected { 200 } else { status };
                let body = if code == 204 {
                    ""
                } else {
                    "PRIVATESECRET response body"
                };
                let location = if code == 302 {
                    "Location: /redirected\r\n"
                } else {
                    ""
                };
                let response = format!(
                    "HTTP/1.1 {code} Test\r\n{location}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(response.as_bytes()).unwrap();
                requests.push(request);
                last_request = Some(Instant::now());
            }
            requests
        });
        let ntfy = Ntfy::parse(&base, "test").unwrap();
        let result = ntfy
            .publish(program.to_str().unwrap(), Alert::Idle, "Demi", CURL_TIMEOUT)
            .await;
        let requests = server.join().unwrap();
        assert_eq!(
            requests.len(),
            1,
            "curl must never follow redirects: {requests:?}"
        );
        assert!(requests[0].starts_with("POST /test "));
        if (200..300).contains(&status) {
            result.unwrap();
        } else {
            let error = result.unwrap_err();
            assert!(!error.contains("PRIVATESECRET"));
            if status == 302 {
                assert!(error.contains("expected HTTP 2xx"), "{error}");
            }
        }
    }
}

fn fake_curl(dir: &Path, extra: &str) -> (String, PathBuf) {
    let program = dir.join("fake curl");
    let record = dir.join("curl.jsonl");
    std::fs::write(&program, format!("#!/usr/bin/python3\nimport sys,json,os,time\nwith open({}, 'a') as f:\n json.dump({{'args':sys.argv[1:],'body':sys.stdin.read(),'pid':os.getpid()}},f)\n f.write('\\n')\nsys.stdout.write('200')\n{extra}\n", serde_json::to_string(&record).unwrap())).unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
    (program.to_string_lossy().into_owned(), record)
}

/// The argv and text are in demi-it push/mod.rs::ntfy_pushes_director_attention_…;
/// the name, the only dynamic part, goes through stdin without control
/// characters.
#[tokio::test]
async fn ntfy_names_reach_curl_stdin_without_control_characters() {
    let temp = tempfile::tempdir().unwrap();
    let (program, log) = fake_curl(temp.path(), "");
    let ntfy = Ntfy::parse("https://example.org", "test").unwrap();
    let name = "$(touch NEVER); @secret\r\nTitle: injected 🎉";
    ntfy.publish(&program, Alert::Idle, name, CURL_TIMEOUT)
        .await
        .unwrap();
    let captured: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(log).unwrap()).unwrap();
    assert_eq!(
        captured["body"],
        format!(
            "$(touch NEVER); @secretTitle: injected 🎉: {}",
            Alert::Idle.text()
        )
    );
    assert!(!temp.path().join("NEVER").exists());
}

#[tokio::test]
async fn ntfy_curl_timeout_and_missing_curl_are_bounded() {
    let temp = tempfile::tempdir().unwrap();
    let ntfy = Ntfy::parse("https://ntfy.sh", "test").unwrap();
    assert!(
        ntfy.publish("/no/such/curl", Alert::Error, "D", CURL_TIMEOUT)
            .await
            .unwrap_err()
            .contains("start")
    );
    let (program, log) = fake_curl(temp.path(), "time.sleep(60)");
    let start = Instant::now();
    assert!(
        ntfy.publish(&program, Alert::Idle, "D", Duration::from_millis(500))
            .await
            .unwrap_err()
            .contains("timed out")
    );
    assert!(start.elapsed() < Duration::from_secs(2));
    let lines = std::fs::read_to_string(log).unwrap();
    let captured: serde_json::Value = serde_json::from_str(lines.lines().last().unwrap()).unwrap();
    let pid = captured["pid"].as_i64().unwrap() as i32;
    assert!(
        nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None).is_err(),
        "timed-out curl must be killed/reaped"
    );
}
