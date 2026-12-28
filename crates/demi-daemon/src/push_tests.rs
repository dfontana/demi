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
        self.publish_cancellable(
            program,
            Message::Director(alert, name.into()),
            timeout,
            cancel,
        )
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
    assert!(!ntfy.artifact_links);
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
    for enabled in [false, true] {
        assert_eq!(
            read(&format!("{base}\nartifact_links={enabled}"))
                .unwrap()
                .ntfy
                .unwrap()
                .artifact_links,
            enabled
        );
    }
    assert!(read(&format!("{base}\nartifact_links='true'")).is_err());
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
fn pending_handoff_retires_only_its_idle_ticket_not_fresh_attention_or_later_work() {
    let temp = tempfile::tempdir().unwrap();
    let d = configured(temp.path());
    let root = director(&d);
    settle(&d.reg, &root, 1, TurnStatus::Done, "director reply");
    let mut snapshot = d.push.condition(&d, &root.id).unwrap().unwrap();
    let mut state = State::default();
    let now = Instant::now();
    assert!(state.evaluate(&snapshot, now).is_empty());
    snapshot.handoff_pending = true;
    snapshot.questions.push("different decision".into());
    assert_eq!(state.evaluate(&snapshot, now), [Alert::Question]);
    snapshot.questions.clear();
    snapshot.handoff_pending = false;
    for ticks in 1..=3 {
        assert!(
            state
                .evaluate(&snapshot, now + ticks * IDLE_SETTLE)
                .is_empty()
        );
    }
    state.work += 1;
    assert!(state.evaluate(&snapshot, now + 4 * IDLE_SETTLE).is_empty());
    assert_eq!(
        state.evaluate(&snapshot, now + 5 * IDLE_SETTLE),
        [Alert::Idle]
    );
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

async fn drain_push_tasks(push: &PushService) {
    let tasks = std::mem::take(&mut *push.tasks.lock().unwrap());
    for task in tasks {
        task.await.unwrap();
    }
}

fn recorded_alerts(log: &Path) -> Vec<(String, String)> {
    let rows = match std::fs::read_to_string(log) {
        Ok(rows) => rows,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return vec![],
        Err(error) => panic!("read curl log: {error}"),
    };
    rows.lines()
        .map(|line| {
            let row: serde_json::Value = serde_json::from_str(line).unwrap();
            let title = row["args"]
                .as_array()
                .unwrap()
                .iter()
                .find_map(|arg| arg.as_str()?.strip_prefix("Title: "))
                .unwrap();
            (title.to_owned(), row["body"].as_str().unwrap().to_owned())
        })
        .collect()
}

fn recorded_titles(log: &Path) -> Vec<String> {
    recorded_alerts(log)
        .into_iter()
        .map(|(title, _)| title)
        .collect()
}

// Same entry point as the periodic daemon check; wait for all curl receipts
// before asserting either the presence or the absence of a post.
async fn check(d: &Daemon, now: Instant) {
    d.push.check(d, now);
    drain_push_tasks(&d.push).await;
}

async fn check_through_idle_settle(d: &Daemon, now: &mut Instant) {
    check(d, *now).await;
    *now += IDLE_SETTLE;
    check(d, *now).await;
}

#[tokio::test]
async fn ntfy_deep_work_and_unclaimed_result_block_idle_until_the_exact_owner_claim() {
    use demi_protocol::delivery::WaitParams;
    use demi_protocol::ids::DeliveryId;

    let temp = tempfile::tempdir().unwrap();
    let (program, log) = fake_curl(temp.path(), "");
    let mut d = configured(temp.path());
    Arc::get_mut(&mut d).unwrap().push = Arc::new(PushService::testing(program));
    let root = director_named(&d, "Tree root");
    let mut parent = record("parent".into());
    parent.parent_id = Some(root.id.clone());
    parent.spec.parent_id = parent.parent_id.clone();
    parent.lifecycle = Lifecycle::Stopped(StopReason::User);
    d.reg.insert_agent(&parent).unwrap();
    let mut delegate = record("delegate".into());
    delegate.parent_id = Some(parent.id.clone());
    delegate.spec.parent_id = delegate.parent_id.clone();
    delegate.depth = 2;
    delegate.lifecycle = Lifecycle::Running;
    d.reg.insert_agent(&delegate).unwrap();
    d.push.start(&d);

    let mut now = Instant::now();
    d.push.run_started(&d, &delegate.id, 1);
    d.reg.set_status(&delegate.id, RunStatus::Thinking).unwrap();
    d.push.run_started(&d, &root.id, 1);
    settle(&d.reg, &root, 1, TurnStatus::Done, "root done");
    d.push.settled(&d, &root.id, 1);
    let root_result = d.reg.result(&root.id, false).unwrap().unwrap();
    assert_eq!(root_result.turn, 1);
    check_through_idle_settle(&d, &mut now).await;
    assert!(
        recorded_alerts(&log).is_empty(),
        "a busy grandchild blocks root idle"
    );

    settle(&d.reg, &delegate, 7, TurnStatus::Done, "delegate done");
    d.reg.set_status(&delegate.id, RunStatus::Idle).unwrap();
    assert!(d.reg.has_pending_delivery(&parent.id).unwrap());
    let owed = d
        .reg
        .pending_deliveries()
        .unwrap()
        .into_iter()
        .find(|row| row.parent_id.as_ref() == Some(&parent.id))
        .expect("delegate's exact pending delivery to its stopped parent");
    assert_eq!(owed.id, DeliveryId::from("delegate/1/7"));
    assert_eq!(owed.worker_id, delegate.id);
    assert_eq!(owed.turn, 1);
    assert_eq!(owed.status, TurnStatus::Done);
    check_through_idle_settle(&d, &mut now).await;
    assert!(
        recorded_alerts(&log).is_empty(),
        "a result owed to the stopped parent still blocks idle"
    );

    let claim = crate::delivery::wait(
        d.clone(),
        None,
        WaitParams {
            ids: Some(vec![delegate.id.clone()]),
            timeout_ms: Some(0),
            ..WaitParams::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(claim.deliveries(), [owed]);
    assert!(!claim.owner_message);
    assert!(d.reg.has_pending_delivery(&parent.id).unwrap());
    check_through_idle_settle(&d, &mut now).await;
    assert!(
        recorded_alerts(&log).is_empty(),
        "reservation alone does not release idle"
    );

    claim.commit().unwrap();
    assert!(!d.reg.has_pending_delivery(&parent.id).unwrap());
    // No row_changed or extra root turn: only the periodic check sees the
    // completed claim. The new candidate must honor the real debounce.
    check(&d, now).await;
    check(&d, now + IDLE_SETTLE - Duration::from_millis(1)).await;
    assert!(recorded_alerts(&log).is_empty());
    check(&d, now + IDLE_SETTLE).await;
    let expected = [(
        "Director settled".to_owned(),
        "Tree root: finished; no agents have work in progress.".to_owned(),
    )];
    assert_eq!(recorded_alerts(&log), expected);
    now += IDLE_SETTLE * 2;
    check_through_idle_settle(&d, &mut now).await;
    assert_eq!(
        recorded_alerts(&log),
        expected,
        "idle is sent once for this root and turn"
    );
    assert_eq!(d.reg.result(&root.id, false).unwrap().unwrap(), root_result);
    d.push.shutdown().await;
}

#[tokio::test]
async fn ntfy_only_rearms_this_root_idle_after_another_successful_turn() {
    use demi_protocol::agent::UsageSnapshot;
    use demi_protocol::ids::Timestamp;
    use demi_protocol::interaction::CloseOutcome;

    let temp = tempfile::tempdir().unwrap();
    let (program, log) = fake_curl(temp.path(), "");
    let mut d = configured(temp.path());
    Arc::get_mut(&mut d).unwrap().push = Arc::new(PushService::testing(program));
    let root = director_named(&d, "Scoped root");
    let mut worker = record("human-parented".into());
    worker.lifecycle = Lifecycle::Running;
    d.reg.insert_agent(&worker).unwrap();
    d.push.start(&d);
    let mut now = Instant::now();
    let original_key = IdleKey {
        director: root.id.clone(),
        turn: 1,
        work: 1,
    };
    let idle_key = || {
        d.push.state.lock().unwrap().roots[&root.id]
            .idle_sent
            .clone()
    };
    let sent = (
        "Director settled".to_owned(),
        "Scoped root: finished; no agents have work in progress.".to_owned(),
    );
    let original_post = std::slice::from_ref(&sent);

    d.push.run_started(&d, &worker.id, 1);
    let request = question("unrelated-question", &worker.id, 1);
    d.reg.open_request(&request, 1).unwrap();
    d.reg
        .set_status(&worker.id, RunStatus::WaitingInput)
        .unwrap();
    d.push.row_changed(&d, &worker.id, now);
    d.push.run_started(&d, &root.id, 1);
    settle(&d.reg, &root, 1, TurnStatus::Done, "first success");
    d.push.settled(&d, &root.id, 1);
    check_through_idle_settle(&d, &mut now).await;
    assert_eq!(
        recorded_alerts(&log),
        original_post,
        "the unrelated open question neither alerts nor blocks root idle"
    );
    assert_eq!(idle_key(), Some(original_key.clone()));

    d.reg
        .close_request(&request.id, CloseOutcome::Answered)
        .unwrap();
    settle(&d.reg, &worker, 1, TurnStatus::Done, "answer consumed");
    d.reg.set_status(&worker.id, RunStatus::Idle).unwrap();
    d.push.row_changed(&d, &worker.id, now);
    d.push.run_started(&d, &worker.id, 2);
    d.reg.set_status(&worker.id, RunStatus::Thinking).unwrap();
    d.push.observe(
        &d,
        &worker.id,
        &AgentEvent::Status {
            status: RunStatus::Thinking,
            detail: None,
        },
    );
    d.push.row_changed(&d, &worker.id, now);
    check_through_idle_settle(&d, &mut now).await;
    assert_eq!(
        recorded_alerts(&log),
        original_post,
        "an unrelated live Thinking status must not re-arm the root"
    );
    assert_eq!(
        d.push.state.lock().unwrap().roots[&root.id].work,
        original_key.work
    );
    settle(&d.reg, &worker, 2, TurnStatus::Done, "another worker turn");
    d.reg.set_status(&worker.id, RunStatus::Idle).unwrap();
    d.push.row_changed(&d, &worker.id, now);
    check_through_idle_settle(&d, &mut now).await;
    assert_eq!(
        recorded_alerts(&log),
        original_post,
        "unrelated work must not re-arm the root"
    );
    assert_eq!(idle_key(), Some(original_key.clone()));

    let usage = UsageSnapshot {
        input: 4,
        output: 2,
        cache_read: 0,
        cache_write: 0,
        cost_usd: None,
        context: None,
        model: None,
        at: Timestamp(2),
    };
    d.reg.set_usage(&root.id, &usage).unwrap();
    d.push.observe(&d, &root.id, &AgentEvent::Usage(usage));
    d.push.row_changed(&d, &root.id, now);
    check_through_idle_settle(&d, &mut now).await;
    assert_eq!(
        recorded_alerts(&log),
        original_post,
        "passive usage must not re-arm a sent key"
    );
    assert_eq!(idle_key(), Some(original_key.clone()));

    d.push.run_started(&d, &root.id, 2);
    d.reg.set_status(&root.id, RunStatus::Thinking).unwrap();
    settle(&d.reg, &root, 2, TurnStatus::Aborted, "not a success");
    d.push.settled(&d, &root.id, 1);
    d.reg.set_status(&root.id, RunStatus::Idle).unwrap();
    d.push.row_changed(&d, &root.id, now);
    check_through_idle_settle(&d, &mut now).await;
    assert_eq!(
        recorded_alerts(&log),
        original_post,
        "an aborted turn is not a fresh idle key"
    );
    assert_eq!(idle_key(), Some(original_key));

    d.push.run_started(&d, &root.id, 3);
    settle(&d.reg, &root, 3, TurnStatus::Done, "fresh success");
    d.push.settled(&d, &root.id, 1);
    check_through_idle_settle(&d, &mut now).await;
    assert_eq!(
        idle_key(),
        Some(IdleKey {
            director: root.id.clone(),
            turn: 3,
            work: 3
        })
    );
    let expected = [sent.clone(), sent];
    assert_eq!(recorded_alerts(&log), expected);
    now += IDLE_SETTLE;
    check_through_idle_settle(&d, &mut now).await;
    assert_eq!(
        recorded_alerts(&log),
        expected,
        "fresh success does not repeat"
    );
    d.push.shutdown().await;
}

#[tokio::test]
async fn ntfy_reopened_registry_baselines_old_idle_error_and_open_question() {
    let temp = tempfile::tempdir().unwrap();
    let (program, log) = fake_curl(temp.path(), "");
    let mut now = Instant::now();
    let (idle, interrupted, waiting) = {
        let mut d = daemon(temp.path());
        Arc::get_mut(&mut d).unwrap().push = Arc::new(PushService::testing(program.clone()));
        let mut interrupted = director_record("Interrupted root".into());
        interrupted.lifecycle = Lifecycle::Interrupted {
            reason: Some("old process exited".into()),
        };
        d.reg
            .insert_scheduled_agent_with_workspace(
                &interrupted,
                None,
                None,
                None,
                true,
                (None, &[]),
            )
            .unwrap();
        settle(
            &d.reg,
            &interrupted,
            1,
            TurnStatus::Error,
            "historical error",
        );
        let waiting = director_named(&d, "Waiting root");
        d.reg
            .open_request(&question("old-question", &waiting.id, 1), 1)
            .unwrap();
        let idle = director_named(&d, "Quiet root");
        d.push.start(&d);
        d.push.run_started(&d, &idle.id, 1);
        settle(
            &d.reg,
            &idle,
            1,
            TurnStatus::Done,
            "settled without push configuration",
        );
        assert!(d.push.condition(&d, &idle.id).unwrap().unwrap().idle);
        check(&d, now).await;
        now += IDLE_SETTLE;
        check(&d, now).await;
        assert!(
            recorded_alerts(&log).is_empty(),
            "push is opt-in even for eligible idle"
        );
        d.push.shutdown().await;
        (idle, interrupted, waiting)
    };

    let mut d = configured(temp.path());
    Arc::get_mut(&mut d).unwrap().push = Arc::new(PushService::testing(program));
    // A still-open request in the DB must be baselined. The real restart
    // journey separately checks the expired request owned by a dead Pi.
    assert_eq!(
        d.reg.open_requests(Some(&waiting.id)).unwrap()[0].id.0,
        "old-question"
    );
    d.push.start(&d);
    check(&d, now).await;
    now += IDLE_SETTLE;
    check(&d, now).await;
    assert!(
        recorded_alerts(&log).is_empty(),
        "restored idle, error and open question are historical"
    );

    d.reg.configure_director_name(Some("Renamed root")).unwrap();
    assert_eq!(
        d.reg.agent(&interrupted.id).unwrap().unwrap().name,
        "Renamed root"
    );
    check(&d, now).await;
    now += IDLE_SETTLE;
    check(&d, now).await;
    assert!(
        recorded_alerts(&log).is_empty(),
        "renaming cannot re-key an old alert"
    );

    d.reg
        .open_request(&question("fresh-question", &waiting.id, 2), 1)
        .unwrap();
    check(&d, now).await;
    let mut expected = vec![(
        "Director needs input".into(),
        format!("Waiting root: {}", Alert::Question.text()),
    )];
    assert_eq!(recorded_alerts(&log), expected);

    d.reg
        .set_lifecycle(&interrupted.id, &Lifecycle::Running)
        .unwrap();
    d.push.run_started(&d, &interrupted.id, 2);
    d.reg.set_status(&interrupted.id, RunStatus::Error).unwrap();
    check(&d, now).await;
    expected.push((
        "Director error".into(),
        format!("Renamed root: {}", Alert::Error.text()),
    ));
    assert_eq!(recorded_alerts(&log), expected);

    d.push.run_started(&d, &idle.id, 2);
    settle(&d.reg, &idle, 2, TurnStatus::Done, "fresh result");
    check(&d, now).await;
    assert_eq!(recorded_alerts(&log), expected, "fresh idle must debounce");
    now += IDLE_SETTLE;
    check(&d, now).await;
    expected.push((
        "Director settled".into(),
        format!("Quiet root: {}", Alert::Idle.text()),
    ));
    assert_eq!(recorded_alerts(&log), expected);

    check(&d, now + IDLE_SETTLE).await;
    assert_eq!(
        recorded_alerts(&log),
        expected,
        "each fresh identity publishes once"
    );
    d.push.shutdown().await;
}

#[tokio::test]
async fn ntfy_active_owner_consumes_idle_without_replay_after_attention_ends() {
    #[derive(Debug)]
    enum End {
        Expire,
        Clear,
        FeedLost,
        Disconnect,
    }

    let temp = tempfile::tempdir().unwrap();
    let (program, log) = fake_curl(temp.path(), "");
    let mut d = configured(temp.path());
    Arc::get_mut(&mut d).unwrap().push = Arc::new(PushService::testing(program));
    let root = director(&d);
    settle(&d.reg, &root, 1, TurnStatus::Done, "historical result");
    d.push.start(&d);
    let first = d.notifications.register_tui();
    let _first_feed = first.start_feed();
    let mut now = Instant::now();
    let check = |d: &Daemon, now| d.push.check_inner(d, &root.id, now, true);
    let mut expected = Vec::new();

    for (i, end) in [End::Expire, End::Clear, End::FeedLost, End::Disconnect]
        .into_iter()
        .enumerate()
    {
        // Keep the first registered feed passive. Only the second view has
        // input. For expiry, put the same old tick outside a shorter nonzero
        // grace instead of waiting for the OS monotonic clock to advance.
        Arc::get_mut(&mut d)
            .unwrap()
            .cfg
            .ntfy
            .as_mut()
            .unwrap()
            .settled_active_grace = Duration::MAX;
        let second = d.notifications.register_tui();
        let second_feed = second.start_feed();
        assert!(second.report_input(Some(0)));
        let seq = 2 + 2 * i as u64;
        settle(&d.reg, &root, seq, TurnStatus::Done, "seen by owner");
        now += IDLE_SETTLE;
        check(&d, now);
        let candidate = d.push.state.lock().unwrap().roots[&root.id]
            .idle_since
            .as_ref()
            .expect("fresh settlement must reach idle debounce")
            .0
            .clone();
        now += IDLE_SETTLE;
        check(&d, now);
        assert_eq!(
            d.push.state.lock().unwrap().roots[&root.id]
                .idle_sent
                .as_ref(),
            Some(&candidate),
            "the eligible idle key must be consumed while the second view is active: {end:?}"
        );
        drain_push_tasks(&d.push).await;
        assert_eq!(
            recorded_titles(&log),
            expected,
            "active second view: {end:?}"
        );

        match end {
            End::Expire => {
                Arc::get_mut(&mut d)
                    .unwrap()
                    .cfg
                    .ntfy
                    .as_mut()
                    .unwrap()
                    .settled_active_grace = Duration::from_millis(1);
            }
            End::Clear => assert!(second.report_input(None)),
            End::FeedLost => drop(second_feed),
            End::Disconnect => drop(second),
        }
        // Check twice, far enough apart for a mistakenly re-armed idle key
        // to pass the settle window. Do this before introducing any new work.
        for _ in 0..2 {
            now += IDLE_SETTLE;
            check(&d, now);
            drain_push_tasks(&d.push).await;
            assert_eq!(
                recorded_titles(&log),
                expected,
                "replayed key after {end:?}"
            );
        }
        settle(
            &d.reg,
            &root,
            seq + 1,
            TurnStatus::Done,
            "new work after attention",
        );
        for _ in 0..2 {
            now += IDLE_SETTLE;
            check(&d, now);
        }
        drain_push_tasks(&d.push).await;
        expected.push("Director settled".to_owned());
        assert_eq!(recorded_titles(&log), expected, "fresh key after {end:?}");
    }
    d.push.shutdown().await;
}

#[tokio::test]
async fn ntfy_urgent_attention_bypasses_active_owner_input() {
    use demi_protocol::interaction::CloseOutcome;

    let temp = tempfile::tempdir().unwrap();
    let (program, log) = fake_curl(temp.path(), "");
    let mut d = configured(temp.path());
    let setup = Arc::get_mut(&mut d).unwrap();
    setup.push = Arc::new(PushService::testing(program));
    setup.cfg.ntfy.as_mut().unwrap().settled_active_grace = Duration::MAX;
    let root = director(&d);
    d.push.start(&d);
    let owner = d.notifications.register_tui();
    let _feed = owner.start_feed();
    assert!(owner.report_input(Some(0)));
    let request = question("live-question", &root.id, 1);
    d.reg.open_request(&request, 1).unwrap();
    let mut expected = vec!["Director needs input"];
    d.push.check_inner(&d, &root.id, Instant::now(), true);
    drain_push_tasks(&d.push).await;
    assert_eq!(recorded_titles(&log), expected);
    d.reg
        .close_request(&request.id, CloseOutcome::Answered)
        .unwrap();
    let mut lead = record("private project".into());
    lead.parent_id = Some(root.id.clone());
    lead.spec.parent_id.clone_from(&lead.parent_id);
    d.reg.insert_agent(&lead).unwrap();
    d.push.owner_handoff(&d, &lead.id);
    drain_push_tasks(&d.push).await;
    expected.push("Project needs input");
    d.push.owner_question(&d);
    drain_push_tasks(&d.push).await;
    expected.push("Agent needs input");
    assert_eq!(recorded_titles(&log), expected);
    assert!(
        recorded_alerts(&log)[1..]
            .iter()
            .all(|(_, body)| body == "Open Inbox in Demi.")
    );
    for (i, (status, title)) in [
        (RunStatus::Error, "Director error"),
        (RunStatus::RateLimited, "Director rate limited"),
    ]
    .into_iter()
    .enumerate()
    {
        d.push.run_started(&d, &root.id, i as u64 + 1);
        d.reg.set_status(&root.id, status).unwrap();
        d.push.check_inner(&d, &root.id, Instant::now(), true);
        drain_push_tasks(&d.push).await;
        expected.push(title);
        assert_eq!(recorded_titles(&log), expected);
    }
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
        // Publish waits for curl to exit. Keep accepting redirects until
        // that causal boundary rather than guessing how long curl needs.
        let (exited, done) = std::sync::mpsc::channel();
        let server = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut requests = Vec::new();
            while Instant::now() < deadline {
                let (mut stream, _) = match listener.accept() {
                    Ok(connection) => connection,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        if done.recv_timeout(Duration::from_millis(5)).is_ok() {
                            break;
                        }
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
            }
            requests
        });
        let ntfy = Ntfy::parse(&base, "test").unwrap();
        let result = ntfy
            .publish(program.to_str().unwrap(), Alert::Idle, "Demi", CURL_TIMEOUT)
            .await;
        let _ = exited.send(());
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
async fn ntfy_artifact_click_stays_off_argv_and_cannot_add_headers() {
    let temp = tempfile::tempdir().unwrap();
    let (program, log) = fake_curl(temp.path(), "");
    let ntfy = Ntfy::parse("https://example.org", "test").unwrap();
    let (_keep_alive, cancel) = tokio::sync::watch::channel(false);
    let url = "http://reviews.example:4567/r/Synthetic_capability-token/";
    ntfy.publish_cancellable(
        &program,
        Message::Artifact(url.into()),
        CURL_TIMEOUT,
        cancel.clone(),
    )
    .await
    .unwrap();
    let recorded = std::fs::read_to_string(&log).unwrap();
    let captured: serde_json::Value = serde_json::from_str(&recorded).unwrap();
    assert_eq!(captured["body"], format!("Click: {url}\n"));
    assert!(
        !captured["args"]
            .to_string()
            .contains("Synthetic_capability")
    );

    let error = ntfy
        .publish_cancellable(
            &program,
            Message::Artifact(format!("{url}\r\nTitle: injected")),
            CURL_TIMEOUT,
            cancel,
        )
        .await
        .unwrap_err();
    assert_eq!(error, "invalid ntfy artifact click URL");
    assert_eq!(std::fs::read_to_string(&log).unwrap(), recorded);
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
