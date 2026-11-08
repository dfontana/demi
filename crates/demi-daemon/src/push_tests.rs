use super::*;
use crate::daemon::history_tests::{daemon, record};
use crate::registry::AgentRecord;
use demi_adapters::driver::Settlement;
use demi_protocol::ids::Timestamp;
use demi_protocol::interaction::InteractionRequest;
use serde_json::json;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

fn configured(dir: &Path) -> Arc<Daemon> {
    let mut d = daemon(dir);
    Arc::get_mut(&mut d).unwrap().cfg.ntfy =
        Some(Ntfy::parse("https://ntfy.sh", "test_only").unwrap());
    d
}

fn director(d: &Daemon) -> AgentRecord {
    let mut a = record("D".into());
    a.role = Role::Director;
    a.spec.role = Role::Director;
    a.depth = 0;
    a.lifecycle = Lifecycle::Running;
    d.reg.insert_agent(&a).unwrap();
    a
}

fn settle(d: &Daemon, a: &AgentRecord, seq: u64, status: TurnStatus) {
    d.reg
        .settle(
            a,
            1,
            seq,
            Timestamp(seq),
            Settlement {
                status,
                text: "not sent to phone".into(),
                error: None,
                usage: None,
            },
        )
        .unwrap();
}

fn question(agent: &AgentId, id: &str) -> InteractionRequest {
    serde_json::from_value(json!({
        "id":id,"agentId":agent,"nativeId":id,"createdAt":1,
        "body":{"kind":"elicitation","request":{"mode":"form","sessionId":"test",
            "message":"Private question never published", "requestedSchema":{"type":"object","properties":{}}}}
    })).unwrap()
}

fn snapshot(service: &PushService, d: &Daemon) -> Option<Alert> {
    let snapshot = service.condition(d).unwrap()?;
    service
        .state
        .lock()
        .unwrap()
        .error(&snapshot)
        .or_else(|| (!snapshot.questions.is_empty()).then_some(Alert::Question))
        .or_else(|| snapshot.idle.then_some(Alert::Idle))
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
    assert_eq!(
        settings.ntfy.unwrap().endpoint,
        "https://ntfy.sh/Demi-test_1"
    );
    assert!(settings.notify.desktop && settings.notify.bell);
    let settings = read("[notify]\ndesktop=false\nbell=false\n[notify.ntfy]\nserver_url='http://localhost:8080/prefix/'\ntopic='test'").unwrap();
    assert!(!settings.notify.desktop && !settings.notify.bell);
    assert_eq!(
        settings.ntfy.unwrap().endpoint,
        "http://localhost:8080/prefix/test"
    );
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

#[test]
fn ntfy_only_successful_director_settlement_with_a_quiet_whole_tree_is_idle() {
    let temp = tempfile::tempdir().unwrap();
    let d = configured(temp.path());
    let service = PushService::default();
    assert_eq!(snapshot(&service, &d), None);
    let a = director(&d);
    assert_eq!(
        snapshot(&service, &d),
        None,
        "new empty director isn't completed work"
    );
    settle(&d, &a, 1, TurnStatus::Done);
    assert_eq!(snapshot(&service, &d), Some(Alert::Idle));
    let mut worker = record("unrelated-worker".into());
    worker.lifecycle = Lifecycle::Running;
    worker.run_status = RunStatus::Thinking;
    d.reg.insert_agent(&worker).unwrap();
    for status in [
        RunStatus::Thinking,
        RunStatus::Tool,
        RunStatus::WaitingInput,
        RunStatus::Compacting,
        RunStatus::Retrying,
        RunStatus::Starting,
        RunStatus::Error,
        RunStatus::RateLimited,
    ] {
        d.reg.set_status(&worker.id, status).unwrap();
        assert_eq!(snapshot(&service, &d), None, "worker {status:?}");
    }
    d.reg.set_status(&worker.id, RunStatus::Idle).unwrap();
    d.reg.apply_live_event(
        &worker.id,
        &AgentEvent::Queue(vec![demi_protocol::event::QueuedMessage {
            text: "waiting follow-up".into(),
            follow_up: true,
            origin: None,
        }]),
    );
    assert_eq!(
        snapshot(&service, &d),
        None,
        "idle row with a queued prompt is not idle"
    );
    d.reg
        .apply_live_event(&worker.id, &AgentEvent::Queue(vec![]));
    for lifecycle in [Lifecycle::Queued, Lifecycle::Starting, Lifecycle::Attached] {
        d.reg.set_lifecycle(&worker.id, &lifecycle).unwrap();
        assert_eq!(snapshot(&service, &d), None, "worker {lifecycle:?}");
    }
    d.reg
        .set_lifecycle(&worker.id, &Lifecycle::Parked { auto: None })
        .unwrap();
    assert_eq!(snapshot(&service, &d), Some(Alert::Idle));
    // A result still owed to a parent is work, even while both rows say idle.
    worker.parent_id = Some(a.id.clone());
    settle(&d, &worker, 1, TurnStatus::Done);
    assert_eq!(snapshot(&service, &d), None);
    let deliveries = d.reg.pending_deliveries().unwrap();
    d.reg
        .delivery_state(
            &deliveries.iter().map(|v| v.id.clone()).collect::<Vec<_>>(),
            crate::registry::DeliveryState::Delivered,
        )
        .unwrap();
    assert_eq!(snapshot(&service, &d), Some(Alert::Idle));
    let req = question(&worker.id, "worker-q");
    d.reg.open_request(&req, 1).unwrap();
    assert_eq!(
        snapshot(&service, &d),
        None,
        "worker question isn't director question or global idle"
    );
    d.reg
        .close_request(&req.id, demi_protocol::interaction::CloseOutcome::Answered)
        .unwrap();
    settle(&d, &a, 2, TurnStatus::Aborted);
    assert_eq!(
        snapshot(&service, &d),
        None,
        "interrupt isn't a successful finish"
    );
}

#[test]
fn ntfy_director_question_error_and_rate_limit_are_not_worker_completions() {
    let temp = tempfile::tempdir().unwrap();
    let d = configured(temp.path());
    let service = PushService::default();
    let a = director(&d);
    service.start(&d, Instant::now());
    let mut worker = record("worker".into());
    worker.lifecycle = Lifecycle::Running;
    worker.run_status = RunStatus::Tool;
    d.reg.insert_agent(&worker).unwrap();
    service.observe(
        &d,
        &worker.id,
        &AgentEvent::Status {
            status: RunStatus::Error,
            detail: None,
        },
    );
    assert_eq!(snapshot(&service, &d), None);
    d.reg
        .open_request(&question(&a.id, "director-q"), 1)
        .unwrap();
    assert_eq!(
        snapshot(&service, &d),
        Some(Alert::Question),
        "director pause alerts even with busy workers"
    );
    service.observe(
        &d,
        &a.id,
        &AgentEvent::Status {
            status: RunStatus::Error,
            detail: None,
        },
    );
    assert_eq!(snapshot(&service, &d), Some(Alert::Error));
    service.observe(
        &d,
        &a.id,
        &AgentEvent::Status {
            status: RunStatus::RateLimited,
            detail: None,
        },
    );
    assert_eq!(snapshot(&service, &d), Some(Alert::RateLimited));
    // A settle-time Idle does not erase the terminal error or produce 'done'.
    service.observe(
        &d,
        &a.id,
        &AgentEvent::Status {
            status: RunStatus::Idle,
            detail: None,
        },
    );
    assert_eq!(snapshot(&service, &d), Some(Alert::RateLimited));
    service.run_started(&d, &a.id, 1);
    service.observe(
        &d,
        &a.id,
        &AgentEvent::Status {
            status: RunStatus::Thinking,
            detail: None,
        },
    );
    assert_eq!(snapshot(&service, &d), Some(Alert::Question));
    for lifecycle in [
        Lifecycle::Failed {
            message: "private details".into(),
        },
        Lifecycle::Interrupted {
            reason: Some("exit 1".into()),
        },
    ] {
        d.reg.set_lifecycle(&a.id, &lifecycle).unwrap();
        assert_eq!(snapshot(&service, &d), Some(Alert::Error));
    }
    d.reg
        .set_lifecycle(
            &a.id,
            &Lifecycle::Stopped(StopReason::RateLimited { resets_at: None }),
        )
        .unwrap();
    assert_eq!(snapshot(&service, &d), Some(Alert::RateLimited));
}

#[tokio::test]
async fn ntfy_inflight_actor_telemetry_blocks_idle_without_changing_public_status() {
    let temp = tempfile::tempdir().unwrap();
    let d = configured(temp.path());
    let service = PushService::default();
    let a = director(&d);
    settle(&d, &a, 1, TurnStatus::Done);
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

fn idle_snapshot(turn: u32) -> Snapshot {
    Snapshot {
        director: "D".into(),
        name: "Demi".into(),
        launch: 1,
        turn,
        error: None,
        persisted_error: false,
        questions: vec![],
        meaningful_busy: false,
        idle: true,
    }
}

#[test]
fn ntfy_transitions_are_silent_on_restart_deduped_and_idle_must_remain_stable() {
    let now = Instant::now();
    let mut state = State::default();
    let old = idle_snapshot(1);
    state.baseline(Some(&old));
    for sec in 0..30 {
        assert!(
            state
                .evaluate(&old, now + Duration::from_secs(sec))
                .is_empty()
        );
    }
    let next = idle_snapshot(2);
    assert!(state.evaluate(&next, now).is_empty());
    assert!(
        state
            .evaluate(&next, now + Duration::from_secs(1))
            .is_empty()
    );
    assert_eq!(state.evaluate(&next, now + IDLE_SETTLE), vec![Alert::Idle]);
    assert!(state.evaluate(&next, now + IDLE_SETTLE * 20).is_empty());
    let mut question = idle_snapshot(2);
    question.idle = false;
    question.questions.push("q1".into());
    assert_eq!(state.evaluate(&question, now), vec![Alert::Question]);
    assert!(state.evaluate(&question, now + IDLE_SETTLE * 20).is_empty());
    question.questions.push("q2".into());
    assert_eq!(state.evaluate(&question, now), vec![Alert::Question]);
}

#[test]
fn ntfy_question_attention_is_independent_of_error_and_rate_limit_attention() {
    let now = Instant::now();
    for error in [Alert::Error, Alert::RateLimited] {
        let mut state = State::default();
        let mut snapshot = idle_snapshot(1);
        snapshot.error = Some(error);
        snapshot.idle = false;
        assert_eq!(state.evaluate(&snapshot, now), vec![error]);
        snapshot.questions.push("new-question".into());
        assert_eq!(state.evaluate(&snapshot, now), vec![Alert::Question]);
        assert!(state.evaluate(&snapshot, now + IDLE_SETTLE * 10).is_empty());
    }
}

#[test]
fn ntfy_passive_stats_busy_samples_never_rearm_a_sent_settlement() {
    let now = Instant::now();
    let mut state = State::default();
    state.baseline(Some(&idle_snapshot(1)));
    let mut snapshot = idle_snapshot(2);
    assert!(state.evaluate(&snapshot, now).is_empty());
    assert_eq!(
        state.evaluate(&snapshot, now + IDLE_SETTLE),
        vec![Alert::Idle]
    );
    for sec in 3..12 {
        // Session statistics cause Usage/row publication while the actor is
        // busy handling receipts, but there is no new meaningful work.
        snapshot.idle = false;
        assert!(
            state
                .evaluate(&snapshot, now + Duration::from_secs(sec))
                .is_empty()
        );
        snapshot.idle = true;
        assert!(
            state
                .evaluate(&snapshot, now + Duration::from_secs(sec + 10))
                .is_empty()
        );
    }
    state.work += 1; // A real director/worker run may re-arm aggregate idle.
    assert!(
        state
            .evaluate(&snapshot, now + Duration::from_secs(30))
            .is_empty()
    );
    assert_eq!(
        state.evaluate(&snapshot, now + Duration::from_secs(32)),
        vec![Alert::Idle]
    );
}

#[test]
fn ntfy_retry_error_identity_does_not_change_when_settlement_advances_turn() {
    let now = Instant::now();
    let mut state = State::default();
    let mut snapshot = idle_snapshot(1);
    snapshot.error = Some(Alert::Error);
    snapshot.idle = false;
    state.runs.entry(snapshot.director.clone()).or_default().run = 1;
    assert_eq!(state.evaluate(&snapshot, now), vec![Alert::Error]);
    snapshot.turn += 1; // auto_retry_end failed, then agent_settled persists.
    assert!(state.evaluate(&snapshot, now + IDLE_SETTLE).is_empty());
    snapshot.error = Some(Alert::RateLimited); // classification may specialize
    assert!(state.evaluate(&snapshot, now + IDLE_SETTLE * 2).is_empty());
    let original = state.error_key(&snapshot);
    state.runs.get_mut(&snapshot.director).unwrap().completed = Some((snapshot.turn, original));
    state.runs.get_mut(&snapshot.director).unwrap().run += 1;
    snapshot.error = None;
    snapshot.persisted_error = true;
    assert!(
        state.evaluate(&snapshot, now + IDLE_SETTLE * 3).is_empty(),
        "the old persisted result still belongs to its original run"
    );
    snapshot.error = Some(Alert::RateLimited);
    snapshot.persisted_error = false;
    assert_eq!(
        state.evaluate(&snapshot, now + IDLE_SETTLE * 4),
        vec![Alert::RateLimited]
    );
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

#[tokio::test]
async fn ntfy_fake_curl_has_only_ios_headers_normal_priority_and_literal_stdin() {
    let temp = tempfile::tempdir().unwrap();
    let (program, log) = fake_curl(temp.path(), "");
    let ntfy = Ntfy::parse("https://example.org/prefix/", "test-topic").unwrap();
    let name = "$(touch NEVER); @secret\r\nTitle: injected 🎉";
    for alert in [
        Alert::Question,
        Alert::Error,
        Alert::RateLimited,
        Alert::Idle,
    ] {
        ntfy.publish(&program, alert, name, CURL_TIMEOUT)
            .await
            .unwrap();
    }
    let lines = std::fs::read_to_string(log).unwrap();
    for (line, alert) in lines.lines().zip([
        Alert::Question,
        Alert::Error,
        Alert::RateLimited,
        Alert::Idle,
    ]) {
        let captured: serde_json::Value = serde_json::from_str(line).unwrap();
        let args: Vec<String> = serde_json::from_value(captured["args"].clone()).unwrap();
        assert_eq!(args[0], "--disable");
        let headers: Vec<_> = args
            .windows(2)
            .filter(|w| w[0] == "--header")
            .map(|w| w[1].as_str())
            .collect();
        let (title, tag, text) = alert.message();
        assert_eq!(
            headers,
            vec![
                "Content-Type: text/plain; charset=utf-8",
                &format!("Title: {title}"),
                &format!("Tags: {tag}"),
                "Priority: 3"
            ]
        );
        assert!(args.windows(2).any(|w| w == ["--data-binary", "@-"]));
        assert!(args.windows(2).any(|w| w == ["--output", "/dev/null"]));
        assert!(
            args.windows(2)
                .any(|w| w == ["--write-out", "%{http_code}"])
        );
        assert_eq!(
            &args[args.len() - 2..],
            ["--url", "https://example.org/prefix/test-topic"]
        );
        assert_eq!(
            captured["body"],
            format!("$(touch NEVER); @secretTitle: injected 🎉: {text}")
        );
        assert!(
            !args
                .iter()
                .any(|a| a == "--location" || a == "--insecure" || a == "--retry")
        );
    }
    assert_eq!(lines.lines().count(), 4);
}

#[tokio::test]
async fn ntfy_transport_failure_timeout_and_missing_curl_are_bounded() {
    let temp = tempfile::tempdir().unwrap();
    let (program, _) = fake_curl(temp.path(), "sys.exit(22)");
    let ntfy = Ntfy::parse("https://ntfy.sh", "test").unwrap();
    assert!(
        ntfy.publish(&program, Alert::Error, "D", CURL_TIMEOUT)
            .await
            .unwrap_err()
            .contains("failed")
    );
    assert!(
        ntfy.publish("/no/such/curl", Alert::Error, "D", CURL_TIMEOUT)
            .await
            .unwrap_err()
            .contains("start")
    );
    let (program, log) = fake_curl(temp.path(), "time.sleep(60)");
    let start = Instant::now();
    assert!(
        ntfy.publish(&program, Alert::Idle, "D", Duration::from_millis(100))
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

#[tokio::test]
async fn ntfy_absent_config_and_restart_baselines_never_spawn_curl() {
    let temp = tempfile::tempdir().unwrap();
    let (program, log) = fake_curl(temp.path(), "");
    let d = daemon(temp.path());
    let a = director(&d);
    let service = Arc::new(PushService {
        curl: program.clone(),
        ..PushService::default()
    });
    service.start(&d, Instant::now());
    service.observe(
        &d,
        &a.id,
        &AgentEvent::Status {
            status: RunStatus::Error,
            detail: None,
        },
    );
    for _ in 0..5 {
        service.check(&d, Instant::now());
    }
    assert!(!log.exists(), "absent config must never invoke curl");
    let temp2 = tempfile::tempdir().unwrap();
    let d = configured(temp2.path());
    let a = director(&d);
    d.reg
        .set_lifecycle(
            &a.id,
            &Lifecycle::Failed {
                message: "old failure".into(),
            },
        )
        .unwrap();
    let service = Arc::new(PushService {
        curl: program,
        ..PushService::default()
    });
    service.check(&d, Instant::now()); // reconciliation is still gated
    service.start(&d, Instant::now());
    for _ in 0..5 {
        service.check(&d, Instant::now());
    }
    tokio::task::yield_now().await;
    assert!(!log.exists(), "startup must not notify an old failure");
}

#[tokio::test]
async fn ntfy_failure_does_not_change_director_or_retry_on_every_poll() {
    let temp = tempfile::tempdir().unwrap();
    let (program, log) = fake_curl(temp.path(), "sys.exit(22)");
    let d = configured(temp.path());
    let a = director(&d);
    let service = Arc::new(PushService {
        curl: program,
        ..PushService::default()
    });
    let now = Instant::now();
    service.start(&d, now); // silent startup baseline
    d.reg.open_request(&question(&a.id, "q"), 1).unwrap();
    service.check(&d, now);
    for _ in 0..100 {
        if service.state.lock().unwrap().failure_logged {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(service.state.lock().unwrap().failure_logged);
    for sec in 1..20 {
        service.check(&d, now + Duration::from_secs(sec));
    }
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert_eq!(std::fs::read_to_string(&log).unwrap().lines().count(), 1);
    assert_eq!(
        d.reg.agent(&a.id).unwrap().unwrap().lifecycle,
        Lifecycle::Running
    );
    assert_eq!(
        d.reg.agent(&a.id).unwrap().unwrap().run_status,
        RunStatus::Idle
    );
    assert_eq!(d.reg.open_requests(Some(&a.id)).unwrap().len(), 1);
    // A later genuine transition still gets one attempt after a failure.
    service.observe(
        &d,
        &a.id,
        &AgentEvent::Status {
            status: RunStatus::Error,
            detail: None,
        },
    );
    service.check(&d, now + Duration::from_secs(21));
    for _ in 0..100 {
        if std::fs::read_to_string(&log).unwrap().lines().count() == 2 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("later transition was not attempted");
}
