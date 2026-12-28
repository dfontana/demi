use super::*;
use crate::daemon::test_support::{director_record, scratch_daemon};
use crate::guard::GuardedProcess;
use crate::journal::Journal;
use crate::paths::events_log;
use crate::util::ulid;
use demi_adapters::driver::{Driver, Harness, Launch};
use demi_adapters::pi::PiHarness;
use demi_protocol::agent::StopReason;
use demi_protocol::ids::AgentId;
use serde_json::{Value, json};
use tokio::process::Command;
use tokio::time::timeout;

/// Before and after use the real Pi codec; only the first writer is run (a
/// real test guard supervising a scripted Unix child). The second writer's
/// deliberately unavailable launcher proves the post-commit error path.
#[derive(Debug)]
struct Unavailable(PiHarness);

impl Harness for Unavailable {
    fn id(&self) -> HarnessId {
        HarnessId::Pi
    }
    fn new_session(&self, id: &AgentId) -> SessionRef {
        self.0.new_session(id)
    }
    fn argv(&self, _: &Launch) -> Result<Vec<String>> {
        Err("fixture: no new Pi".into())
    }
    fn driver(&self, id: AgentId, launch: u32, cwd: PathBuf) -> Box<dyn Driver> {
        self.0.driver(id, launch, cwd)
    }
    fn entry_tail(&self, _: &SessionRef) -> Option<String> {
        None
    }
    fn validate_thinking(&self, level: &str) -> Result<()> {
        self.0.validate_thinking(level)
    }
}

struct Fixture {
    _home: tempfile::TempDir,
    actor: Actor,
    old: SessionRef,
}

impl Fixture {
    fn new(lifecycle: Lifecycle) -> Self {
        Self::with_old_task(lifecycle, None)
    }

    fn with_old_task(lifecycle: Lifecycle, never_launched_task: Option<&str>) -> Self {
        Self::with_data_root(lifecycle, never_launched_task, |home| home.join("data"))
    }

    fn with_data_root(
        lifecycle: Lifecycle,
        never_launched_task: Option<&str>,
        data_root: impl FnOnce(&Path) -> PathBuf,
    ) -> Self {
        let (home, mut d) = scratch_daemon();
        let cfg = &mut std::sync::Arc::get_mut(&mut d).unwrap().cfg;
        cfg.paths.data = data_root(home.path());
        let harness = PiHarness {
            data: cfg.paths.data.clone(),
            command: vec!["/bin/sh".into()],
        };
        let mut rec = director_record(AgentId(ulid()));
        rec.cwd = home.path().into();
        rec.spec.cwd = rec.cwd.clone();
        rec.spec.task = never_launched_task.map(str::to_owned);
        rec.lifecycle = lifecycle;
        rec.session_ref = harness.new_session(&rec.id);
        let path = pi_file(&rec.session_ref).unwrap();
        private_dirs(path.parent().unwrap()).unwrap();
        fs::write(path, b"immutable old Pi bytes\n").unwrap();
        let dir = cfg.paths.agent_dir(&rec.id);
        private_dirs(&dir).unwrap();
        cfg.harness = std::sync::Arc::new(Unavailable(harness));
        d.reg.insert_agent(&rec).unwrap();
        if never_launched_task.is_none() {
            d.reg.insert_launch(&rec.id, 1).unwrap();
        }
        let mut actor = Actor::new(d, rec.id, Default::default());
        actor.load_dormant().unwrap();
        Self {
            _home: home,
            actor,
            old: rec.session_ref,
        }
    }

    fn params(&self) -> FreshParams {
        let rec = self.actor.record().unwrap();
        FreshParams {
            expected: self.actor.d.reg.conversation(&rec.id).unwrap(),
            id: rec.id,
            name: rec.name,
            operation_id: ulid(),
        }
    }

    fn next_session(&self) -> SessionRef {
        conversation_session(self.old.clone(), self.params().expected.generation + 1).unwrap()
    }

    async fn live(data: Value, on_eof: &str) -> Self {
        Self::new(Lifecycle::Running).start_live(data, on_eof).await
    }

    async fn start_live(mut self, mut data: Value, on_eof: &str) -> Self {
        let actor = &mut self.actor;
        let dir = actor.d.cfg.paths.agent_dir(&actor.id);
        let cwd = actor.record().unwrap().cwd;
        let session_file = pi_file(&self.old).unwrap();
        if data["sessionFile"] == "$PI_SESSION_FILE" {
            data["sessionFile"] = json!(session_file);
        }
        let mut cmd = Command::new("/bin/sh");
        cmd.args([
            "-c",
            &format!(
                r#"
            IFS= read -r request || exit 71
            case "$request" in *get_state*) ;; *) exit 72 ;; esac
            printf '\n%s\n' "$1"
            if IFS= read -r unexpected; then exit 73; fi
            {on_eof}
        "#
            ),
            "fixture",
            &json!({"type":"response","command":"get_state","id":"d1","success":true,"data":data})
                .to_string(),
        ])
        .current_dir(&cwd);
        writer::write_atomic(&dir.join(launch_json(1)), &serde_json::to_vec(&json!({
            "argv":["fixture","--mode","rpc","--session",session_file,"--session-dir",session_file.parent().unwrap()],
            "cwd":cwd
        })).unwrap()).unwrap();
        let GuardedProcess {
            mut child,
            lifeline,
            ready,
        } = crate::guard::start_fixture_writer(cmd, &dir);
        let mut conn = Stdio::new(
            Journal::create(&dir.join(events_log(1))).unwrap(),
            child.stdin.take().unwrap(),
            child.stdout.take().unwrap(),
            child.stderr.take().unwrap(),
        );
        conn.child = Some(child);
        conn.lifeline = Some(lifeline);
        actor.conn = Some(conn);
        actor.codec = Some(actor.d.cfg.harness.driver(actor.id.clone(), 1, cwd));
        actor.rpc_live.store(true, Ordering::Relaxed);
        timeout(PROBE_TIMEOUT, ready.wait()).await.unwrap().unwrap();
        self
    }

    async fn fresh(&mut self, params: &FreshParams) -> Result<FreshResult> {
        let (reply, receipt) = oneshot::channel();
        timeout(
            Duration::from_secs(10),
            self.actor.command(super::super::Cmd::Fresh {
                params: params.clone(),
                reply,
            }),
        )
        .await
        .unwrap();
        receipt.await.unwrap().map_err(|e| e.to_string())
    }

    async fn finish_old(&mut self) {
        self.actor.close_stdin().await;
        timeout(QUIT_TIMEOUT, async {
            while self.actor.conn.is_some() {
                let event = next_pipe(&mut self.actor.conn).await;
                self.actor.pipe_event(event).await;
            }
        })
        .await
        .unwrap();
    }

    fn assert_old(&self, p: &FreshParams) {
        assert_eq!(self.actor.d.reg.conversation(&p.id).unwrap(), p.expected);
        assert_eq!(self.actor.record().unwrap().session_ref, self.old);
        assert_eq!(
            fs::read(pi_file(&self.old).unwrap()).unwrap(),
            b"immutable old Pi bytes\n"
        );
        assert!(self.actor.d.reg.fresh_receipt(p).unwrap().is_none());
    }
}

fn state(count: u32) -> Value {
    json!({"sessionFile":"$PI_SESSION_FILE","isStreaming":false,"isCompacting":false,"pendingMessageCount":count,
        "model":{"id":"current","provider":"fixture"},"thinkingLevel":"high"})
}

#[tokio::test]
async fn clean_eof_reap_commits_before_startup_and_never_writes_a_prompt() {
    let mut f = Fixture::live(state(0), "exit 0").await;
    let p = f.params();
    let new = f.next_session();
    let receipt = f.fresh(&p).await.unwrap();
    assert_eq!(receipt.generation, 1);
    assert_eq!(
        receipt.startup_notice.as_deref(),
        Some("fixture: no new Pi")
    );
    let rec = f.actor.record().unwrap();
    assert_eq!(rec.id, p.id);
    assert_eq!(rec.session_ref, new);
    assert_eq!(rec.model.as_deref(), Some("fixture/current"));
    assert_eq!(rec.spec.thinking.as_deref(), Some("high"));
    assert_eq!(
        fs::read(pi_file(&f.old).unwrap()).unwrap(),
        b"immutable old Pi bytes\n"
    );
    assert!(!pi_file(&new).unwrap().exists());
    let current = f.actor.d.reg.conversation(&p.id).unwrap();
    assert_eq!(
        (current.generation, current.first_launch, current.launch),
        (1, 2, 1)
    );
    let floor = Cursor {
        launch: 2,
        seq: 0,
        idx: 0,
    };
    assert_eq!(f.actor.cursor, Some(floor));
    assert!(
        f.actor
            .ring
            .lock()
            .unwrap()
            .after(floor)
            .unwrap()
            .is_empty()
    );
    assert!(f.actor.conn.is_none());
    // Exact receipt is read-only even if a later condition would bar a new operation.
    assert_eq!(f.fresh(&p).await.unwrap().generation, 1);
    // Booting a dormant actor after this commit must not replay old input or
    // resurrect the old live ring, even though launch 2 never began.
    let mut restored = Actor::new(f.actor.d.clone(), rec.id, Default::default());
    restored.load_dormant().unwrap();
    assert_eq!(restored.cursor, Some(floor));
    assert_eq!(restored.launch, 1);
    assert!(restored.conn.is_none());
}

#[tokio::test]
async fn missing_or_nonempty_native_queue_proof_keeps_the_live_writer() {
    for data in [state(1), json!({"isStreaming":false,"isCompacting":false})] {
        let mut f = Fixture::live(data, "exit 0").await;
        let p = f.params();
        assert!(f.fresh(&p).await.unwrap_err().contains("did not confirm"));
        assert!(f.actor.conn.as_ref().unwrap().accepts_input());
        assert!(f.actor.record().unwrap().stop_intent.is_none());
        f.assert_old(&p);
        f.finish_old().await;
    }
}

#[tokio::test]
async fn no_probe_path_or_mismatched_path_cannot_prove_a_persistent_writer() {
    for path in [None, Some(Value::Null), Some(json!("/different.jsonl"))] {
        let mut telemetry = state(0);
        if let Some(path) = path {
            telemetry["sessionFile"] = path;
        } else {
            telemetry.as_object_mut().unwrap().remove("sessionFile");
        }
        let mut f = Fixture::live(telemetry, "exit 0").await;
        let p = f.params();
        assert!(f.fresh(&p).await.unwrap_err().contains("session file"));
        f.assert_old(&p);
        f.finish_old().await;
    }
}

#[tokio::test]
async fn nonzero_exit_or_late_old_work_does_not_rotate() {
    for (shell, refusal) in [
        ("exit 9", "clean shutdown"),
        (
            r#"printf '%s\n' '{"type":"agent_start"}'; exit 0"#,
            "new work during shutdown",
        ),
    ] {
        let mut f = Fixture::live(state(0), shell).await;
        let p = f.params();
        let error = f.fresh(&p).await.unwrap_err();
        assert!(error.contains(refusal), "{error}");
        f.assert_old(&p);
        assert!(!pi_file(&f.next_session()).unwrap().exists());
    }
}

#[tokio::test]
async fn stopped_or_parked_requires_an_available_lock_and_positive_fence_resolution() {
    for lifecycle in [
        Lifecycle::Parked { auto: None },
        Lifecycle::Stopped(StopReason::User),
    ] {
        let mut f = Fixture::new(lifecycle);
        let p = f.params();
        // Startup may leave the last observed active status/stop intent on
        // a dormant row until the guard proves cleanup. They are not a turn.
        f.actor.set_run_status(RunStatus::Thinking).unwrap();
        f.actor
            .d
            .reg
            .set_stop_intent(&p.id, Some(StopMode::Park))
            .unwrap();
        let dir = f.actor.d.cfg.paths.agent_dir(&p.id);
        let lock = writer::acquire(&dir).unwrap();
        writer::arm(&lock, &dir, "headless-1").unwrap();
        assert!(f.fresh(&p).await.unwrap_err().contains("unresolved writer"));
        drop(lock);
        assert!(f.fresh(&p).await.unwrap_err().contains("unresolved writer"));
        f.assert_old(&p);
        let lock = writer::lock_existing(&dir).unwrap();
        writer::resolve(&lock, &dir, "headless-1", Proof::Reaped).unwrap();
        drop(lock);
        // Neither the journal nor launch manifest is needed after proven stop.
        assert_eq!(f.fresh(&p).await.unwrap().generation, 1);
    }
}

#[tokio::test]
async fn daemon_shutdown_during_eof_drain_leaves_only_the_old_park_intent() {
    let mut f = Fixture::live(
        state(0),
        ": > cutoff; while [ ! -f release ]; do sleep 0.05; done",
    )
    .await;
    let p = f.params();
    let d = f.actor.d.clone();
    let cwd = f.actor.record().unwrap().cwd;
    let (fresh, ()) = tokio::join!(f.fresh(&p), async {
        timeout(Duration::from_secs(3), async {
            while !cwd.join("cutoff").exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        // This is observed by the test peer *after* stdin closed but before
        // the child can exit, so the durable marker cannot be a reap effect.
        let rec = d.reg.require_agent(&p.id).unwrap();
        assert_eq!(rec.stop_intent.unwrap().mode, StopMode::Park);
        assert_eq!(d.reg.conversation(&p.id).unwrap(), p.expected);
        d.begin_shutdown();
        fs::write(cwd.join("release"), b"").unwrap();
    });
    assert!(fresh.unwrap_err().contains("shutting down"));
    f.finish_old().await;
    f.assert_old(&p);
    assert_eq!(
        f.actor.record().unwrap().stop_intent.unwrap().mode,
        StopMode::Park
    );
}

#[tokio::test]
async fn cancelled_first_dispatch_still_owes_its_seed_before_fresh() {
    let mut f = Fixture::with_old_task(Lifecycle::Stopped(StopReason::User), Some("old task"));
    let p = f.params();
    assert_eq!(p.expected.launch, 0);
    assert!(
        f.fresh(&p)
            .await
            .unwrap_err()
            .contains("original task pending")
    );
    f.assert_old(&p);
    assert_eq!(
        f.actor.record().unwrap().spec.task.as_deref(),
        Some("old task")
    );
}

fn symlink_data_root(home: &Path) -> PathBuf {
    fs::create_dir_all(home.join("actual/target")).unwrap();
    let alias = home.join("alias");
    std::os::unix::fs::symlink("actual/target", &alias).unwrap();
    alias
}

fn parent_dir_data_root(home: &Path) -> PathBuf {
    symlink_data_root(home).join("../data/demi")
}

#[tokio::test]
async fn parent_dir_in_parked_session_path_is_refused_before_commit() {
    let parked = Lifecycle::Parked { auto: None };
    let mut f = Fixture::with_data_root(parked.clone(), None, parent_dir_data_root);
    let p = f.params();
    let outcome = f.actor.fresh(&p).await;
    assert!(
        matches!(&outcome, Err(FreshError::Refused(reason)) if reason.contains("'..'")),
        "expected a path refusal without a commit, got {outcome:?}"
    );
    f.assert_old(&p);
    let rec = f.actor.record().unwrap();
    assert_eq!(rec.lifecycle, parked);
    assert!(rec.stop_intent.is_none());
    assert!(f.actor.conn.is_none());
}

#[tokio::test]
async fn parent_dir_in_live_session_path_is_refused_before_closing_input() {
    let mut f = Fixture::with_data_root(Lifecycle::Running, None, parent_dir_data_root)
        .start_live(state(0), "exit 0")
        .await;
    let p = f.params();
    let outcome = f.actor.fresh(&p).await;
    assert!(
        matches!(&outcome, Err(FreshError::Refused(reason)) if reason.contains("'..'")),
        "expected a path refusal without closing the writer, got {outcome:?}"
    );
    f.assert_old(&p);
    assert!(f.actor.conn.as_ref().unwrap().accepts_input());
    assert!(f.actor.record().unwrap().stop_intent.is_none());
    f.finish_old().await;
}

#[tokio::test]
async fn symlink_data_root_without_parent_dir_keeps_its_literal_session_path() {
    let mut f = Fixture::with_data_root(Lifecycle::Parked { auto: None }, None, |home| {
        symlink_data_root(home).join("demi")
    });
    let p = f.params();
    let new = f.next_session();
    let receipt = f.fresh(&p).await.unwrap();
    assert_eq!(receipt.generation, 1);
    assert_eq!(f.actor.record().unwrap().session_ref, new);
    let path = pi_file(&new).unwrap();
    assert!(path.starts_with(f._home.path().join("alias/demi")));
    assert!(path.parent().unwrap().is_dir());
}

#[tokio::test]
async fn occupied_minted_file_or_active_receipt_prevents_cutoff() {
    let mut f = Fixture::new(Lifecycle::Parked { auto: None });
    let p = f.params();
    let next = f.next_session();
    let path = pi_file(&next).unwrap();
    std::os::unix::fs::symlink("missing-target", path).unwrap();
    assert!(f.fresh(&p).await.unwrap_err().contains("already exists"));
    fs::remove_file(path).unwrap();
    let (reply, _pending) = oneshot::channel();
    f.actor
        .receipts
        .delivery
        .insert("old-push".into(), reply.into());
    assert!(
        f.fresh(&p)
            .await
            .unwrap_err()
            .contains("outstanding receipt")
    );
    f.assert_old(&p);
}
