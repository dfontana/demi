//! Real Linux filesystem-stage crash/drain acceptance, using private test hooks only.
//! The helper is the current unit-test executable, not a product Write entry point;
//! agents remain in-process tasks. No provider, credentials or network is installed.
use super::*;
use super::{runtime_tests::second_wait, writer_tests::parked_wait_fixture};
use demi_core::{AgentState, Command, InvocationState, Runtime, RuntimeConfig};
use std::{
    ffi::OsString,
    fs,
    io::Read,
    os::unix::{fs::MetadataExt, process::ExitStatusExt},
    path::{Path, PathBuf},
    process::{Child, Command as ProcessCommand, ExitStatus, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use tokio::time::{sleep, timeout};

const MARKER: &str = "private-file-edit-filesystem-stage-v1";
const HELPER: &str = "file_edit::subprocess_tests::filesystem_stage_helper";
const WAIT: Duration = Duration::from_secs(10);
const OUTPUT_LIMIT: usize = 64 * 1024;

fn config() -> RuntimeConfig {
    RuntimeConfig {
        max_workers: 1,
        poll_interval: Duration::from_millis(2),
    }
}
fn host(hooks: WriteHooks) -> Arc<ApprovedFileWriteHost> {
    Arc::new(ApprovedFileWriteHost {
        hooks: std::sync::Mutex::new(Some(hooks)),
    })
}
async fn start(store: &Store) -> Runtime {
    Runtime::start_write_dispatch(
        store.clone(),
        config(),
        Arc::new(ApprovedFileWriteHost::default()),
    )
    .await
    .unwrap()
}

// Only this definite pre-operation lock failure permits an open retry. Neither a
// runtime/effect/process nor any other Store error is automatically retried.
async fn open(path: &Path) -> Store {
    timeout(WAIT, async {
        loop {
            match Store::open(path).await {
                Ok(store) => return store,
                Err(error)
                    if matches!(
                        error.downcast_ref::<fs::TryLockError>(),
                        Some(fs::TryLockError::WouldBlock)
                    ) =>
                {
                    sleep(Duration::from_millis(2)).await;
                }
                Err(error) => panic!("fixture Store open: {error:#}"),
            }
        }
    })
    .await
    .expect("previous fixture Store worker must close")
}
async fn externally_locked(path: &Path) {
    let error = Store::open(path)
        .await
        .err()
        .expect("subprocess must retain the OS Store lock");
    assert!(
        matches!(
            error.downcast_ref::<fs::TryLockError>(),
            Some(fs::TryLockError::WouldBlock)
        ),
        "{error:#}"
    );
}
async fn lease_retained(store: &Store) {
    let error = Runtime::start_write_dispatch(
        store.clone(),
        config(),
        Arc::new(ApprovedFileWriteHost::default()),
    )
    .await
    .err()
    .expect("same-Store supervisor lease must be retained");
    assert_eq!(
        error.to_string(),
        "a Demi runtime is already running for this store"
    );
}
fn signal(dir: &Path, name: &str) {
    let path = dir.join(name);
    assert!(!path.exists(), "barriers are single-use");
    let writing = dir.join(format!("{name}.writing"));
    fs::write(&writing, MARKER).unwrap();
    fs::rename(writing, path).unwrap(); // publish complete barrier bytes atomically
}
async fn barrier(dir: &Path, name: &str) {
    timeout(WAIT, async {
        loop {
            match fs::read(dir.join(name)) {
                Ok(bytes) => {
                    assert_eq!(bytes, MARKER.as_bytes());
                    return;
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    sleep(Duration::from_millis(2)).await
                }
                Err(error) => panic!("fixture barrier: {error}"),
            }
        }
    })
    .await
    .expect("fixture barrier timed out");
}

#[derive(Debug, PartialEq, Eq)]
struct ObservedFile {
    name: OsString,
    bytes: Vec<u8>,
    inode: u64,
    mode: u32,
    modified: (i64, i64),
    changed: (i64, i64),
}
fn files(root: &Path) -> Vec<ObservedFile> {
    let mut files: Vec<_> = fs::read_dir(root)
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            let metadata = entry.metadata().unwrap();
            assert!(metadata.is_file());
            ObservedFile {
                name: entry.file_name(),
                bytes: fs::read(entry.path()).unwrap(),
                inode: metadata.ino(),
                mode: metadata.mode(),
                modified: (metadata.mtime(), metadata.mtime_nsec()),
                changed: (metadata.ctime(), metadata.ctime_nsec()),
            }
        })
        .collect();
    files.sort_by(|a, b| a.name.cmp(&b.name));
    files
}
fn staged(root: &Path) {
    assert_eq!(fs::read(root.join("file")).unwrap(), b"before");
    let observed = files(root);
    assert_eq!(observed.len(), 2);
    let temporary = observed
        .iter()
        .find(|file| file.name.to_string_lossy().starts_with(".demi-write-"))
        .unwrap();
    assert_eq!(temporary.bytes, b"after");
}

// A deliberately narrow child owner: both pipes are continuously drained with
// bounded retained output; every exit, panic and timeout kills/reaps the child.
struct Helper {
    child: Child,
    stdout: Option<thread::JoinHandle<Vec<u8>>>,
    stderr: Option<thread::JoinHandle<Vec<u8>>>,
    deadline: Instant,
}
fn drain(mut pipe: impl Read + Send + 'static) -> thread::JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut output = Vec::new();
        let mut buffer = [0; 4096];
        loop {
            let count = pipe.read(&mut buffer).unwrap();
            if count == 0 {
                return output;
            }
            let retain = count.min((OUTPUT_LIMIT + 1).saturating_sub(output.len()));
            output.extend_from_slice(&buffer[..retain]);
        }
    })
}
impl Helper {
    fn spawn(dir: &Path, mode: &str) -> Self {
        let dir = dir.canonicalize().unwrap();
        let mut child = ProcessCommand::new(std::env::current_exe().unwrap())
            .env_clear()
            .current_dir(&dir)
            .args(["--exact", HELPER, "--nocapture", "--test-threads=1"])
            .env("DEMI_FS_STAGE_MARKER", MARKER)
            .env("DEMI_FS_STAGE_DIR", &dir)
            .env("DEMI_FS_STAGE_MODE", mode)
            .env("TMPDIR", dir.parent().unwrap())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let stdout = Some(drain(child.stdout.take().unwrap()));
        let stderr = Some(drain(child.stderr.take().unwrap()));
        Self {
            child,
            stdout,
            stderr,
            deadline: Instant::now() + Duration::from_secs(30),
        }
    }
    async fn barrier(&mut self, dir: &Path, name: &str) {
        timeout(WAIT, async {
            while !dir.join(name).exists() {
                if let Some(status) = self.child.try_wait().unwrap() {
                    let (stdout, stderr) = self.output();
                    panic!(
                        "helper exited before {name}: {status}; stdout={}; stderr={}",
                        String::from_utf8_lossy(&stdout),
                        String::from_utf8_lossy(&stderr)
                    );
                }
                sleep(Duration::from_millis(2)).await;
            }
            assert_eq!(fs::read(dir.join(name)).unwrap(), MARKER.as_bytes());
        })
        .await
        .expect("subprocess did not reach its barrier");
    }
    fn output(&mut self) -> (Vec<u8>, Vec<u8>) {
        (
            self.stdout.take().unwrap().join().unwrap(),
            self.stderr.take().unwrap().join().unwrap(),
        )
    }
    async fn finish(mut self, kill: bool) {
        if kill {
            self.child.kill().unwrap();
        }
        let status: ExitStatus = loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                break status;
            }
            assert!(
                Instant::now() < self.deadline,
                "fixture subprocess timed out"
            );
            sleep(Duration::from_millis(2)).await;
        };
        let (stdout, stderr) = self.output();
        assert!(
            stdout.len() <= OUTPUT_LIMIT && stderr.len() <= OUTPUT_LIMIT,
            "helper output limit"
        );
        assert!(stderr.is_empty(), "{}", String::from_utf8_lossy(&stderr));
        if kill {
            assert_eq!(status.signal(), Some(9));
        } else {
            assert!(
                status.success(),
                "{status}: {}",
                String::from_utf8_lossy(&stdout)
            );
        }
    }
}
impl Drop for Helper {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        for pipe in [&mut self.stdout, &mut self.stderr] {
            if let Some(pipe) = pipe.take() {
                let _ = pipe.join();
            }
        }
    }
}

async fn ready_root(store: &Store, name: &str) -> String {
    let agent = store
        .execute(
            &format!("create-{name}"),
            Command::CreateRoot { name: name.into() },
        )
        .await
        .unwrap()
        .agent_id;
    store
        .execute(
            &format!("send-{name}"),
            Command::Send {
                target_id: agent.clone(),
                source_id: None,
                text: "offline work".into(),
            },
        )
        .await
        .unwrap();
    agent
}
async fn state(store: &Store, request: &ApprovalRequest, expected: InvocationState) {
    let parked = store.parked_approval(&request.invocation_id).await.unwrap();
    assert_eq!(parked.approval.invocation_state, expected);
    assert!(parked.result.is_none(), "no invented result pair");
}
async fn until_state(store: &Store, request: &ApprovalRequest, expected: InvocationState) {
    timeout(WAIT, async {
        while store
            .approval(&request.invocation_id)
            .await
            .unwrap()
            .invocation_state
            != expected
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn real_filesystem_stage_sigkill_restart_is_unknown_never_replayed_or_scavenged() {
    for boundary in ["stage", "effect"] {
        let (dir, root, store, _agent, request) = parked_wait_fixture().await;
        fs::write(dir.path().join("fixture-only"), MARKER).unwrap();
        state(&store, &request, InvocationState::Intent).await;
        drop(store);
        let mut helper = Helper::spawn(dir.path(), boundary);
        helper.barrier(dir.path(), "crash-ready").await;
        externally_locked(&dir.path().join("db.sqlite")).await;
        if boundary == "stage" {
            staged(&root);
        } else {
            assert_eq!(fs::read(root.join("file")).unwrap(), b"after");
            assert_eq!(files(&root).len(), 1);
        }
        let observed = files(&root);
        helper.finish(true).await; // actual SIGKILL, not a graceful Store drop
        assert_eq!(files(&root), observed);
        Helper::spawn(dir.path(), &format!("recover-{boundary}"))
            .finish(false)
            .await;
        assert_eq!(
            files(&root),
            observed,
            "reopen/recovery must not scavenge or replay"
        );
        // Only explicit fixture housekeeping removes the observed crash leftover.
        for file in observed {
            if file.name.to_string_lossy().starts_with(".demi-write-") {
                fs::remove_file(root.join(file.name)).unwrap();
            }
        }
        assert_eq!(files(&root).len(), 1);
    }
}

#[tokio::test(flavor = "current_thread")]
async fn real_filesystem_stage_subprocess_fences_drain_capacity_and_store_ownership() {
    for mode in ["cancel", "revoke", "regrant", "shutdown", "drop"] {
        let (dir, root, store, _agent, request) = parked_wait_fixture().await;
        second_wait(&store, &request).await;
        fs::write(dir.path().join("fixture-only"), MARKER).unwrap();
        drop(store);
        let mut helper = Helper::spawn(dir.path(), mode);
        helper.barrier(dir.path(), "stage-ready").await;
        staged(&root);
        externally_locked(&dir.path().join("db.sqlite")).await;
        signal(dir.path(), "stage-probed");
        helper.barrier(dir.path(), "cleanup-ready").await;
        staged(&root);
        externally_locked(&dir.path().join("db.sqlite")).await;
        signal(dir.path(), "cleanup-probed");
        helper.finish(false).await;
        assert_eq!(
            files(&root).len(),
            1,
            "joined cleanup removed its real stage: {mode}"
        );
        assert_eq!(
            fs::read(root.join("file")).unwrap(),
            if matches!(mode, "cancel" | "revoke" | "regrant") {
                b"after".as_slice()
            } else {
                b"before".as_slice()
            }
        );
        // A separate Store can open only after the helper's entire process exits.
        let store = open(&dir.path().join("db.sqlite")).await;
        state(&store, &request, InvocationState::Unknown).await;
    }
}

// In normal suite invocation the helper is inert. An explicit private marker,
// isolated canonical direct child of the fixture temp root, marker file and CWD are
// all required before opening a DB or constructing an effect runtime.
#[tokio::test(flavor = "current_thread")]
async fn filesystem_stage_helper() {
    if std::env::var("DEMI_FS_STAGE_MARKER").ok().as_deref() != Some(MARKER) {
        return;
    }
    let dir = PathBuf::from(std::env::var_os("DEMI_FS_STAGE_DIR").unwrap());
    assert_eq!(dir.canonicalize().unwrap(), dir);
    assert_eq!(
        dir.parent().unwrap(),
        std::env::temp_dir().canonicalize().unwrap()
    );
    assert!(
        dir.file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with(".tmp")
    );
    assert!(!fs::symlink_metadata(&dir).unwrap().file_type().is_symlink());
    assert_eq!(std::env::current_dir().unwrap(), dir);
    assert_eq!(
        fs::read(dir.join("fixture-only")).unwrap(),
        MARKER.as_bytes()
    );
    assert_eq!(dir.join("root").canonicalize().unwrap(), dir.join("root"));
    assert!(std::env::vars_os().all(|(name, _)| matches!(
        name.to_str(),
        Some("DEMI_FS_STAGE_MARKER" | "DEMI_FS_STAGE_DIR" | "DEMI_FS_STAGE_MODE" | "TMPDIR")
    )));
    let mode = std::env::var("DEMI_FS_STAGE_MODE").unwrap();
    assert!(matches!(
        mode.as_str(),
        "stage"
            | "effect"
            | "recover-stage"
            | "recover-effect"
            | "cancel"
            | "revoke"
            | "regrant"
            | "shutdown"
            | "drop"
    ));
    let store = open(&dir.join("db.sqlite")).await;
    let request = store
        .parked_approval("effect parked")
        .await
        .unwrap()
        .approval
        .request;
    if mode.starts_with("recover-") {
        recover(&dir, &store, &request).await;
    } else if matches!(mode.as_str(), "stage" | "effect") {
        crash(&dir, &store, request, &mode).await;
    } else {
        drain_fence(&dir, &store, request, &mode).await;
    }
}

async fn crash(dir: &Path, store: &Store, request: ApprovalRequest, boundary: &str) {
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let gate = Box::pin(async move {
        entered_tx.send(()).unwrap();
        std::future::pending::<()>().await;
    });
    let hooks = if boundary == "stage" {
        WriteHooks {
            after_stage: Some(gate),
            ..WriteHooks::default()
        }
    } else {
        // This hook runs only AFTER real rename AND directory fsync, before the
        // borrowed host returns and before the runtime can persist final success.
        WriteHooks {
            after_effect: Some(gate),
            ..WriteHooks::default()
        }
    };
    let runtime = Runtime::start_write_dispatch(store.clone(), config(), host(hooks))
        .await
        .unwrap();
    assert!(
        runtime
            .dispatch_approved_write(request.clone())
            .await
            .unwrap()
    );
    timeout(WAIT, entered_rx).await.unwrap().unwrap();
    state(store, &request, InvocationState::Started).await;
    assert_eq!(
        store
            .snapshot(
                &store
                    .approval(&request.invocation_id)
                    .await
                    .unwrap()
                    .agent_id
            )
            .await
            .unwrap()
            .agent
            .state,
        AgentState::Running
    );
    signal(dir, "crash-ready");
    // Parent owns the bounded kill/reap watchdog. Never gracefully release this
    // hook or finalize an outcome on this crash path.
    std::future::pending::<()>().await;
}

async fn recover(dir: &Path, store: &Store, request: &ApprovalRequest) {
    let observed = files(&dir.join("root"));
    state(store, request, InvocationState::Started).await;
    let before = store.parked_approval(&request.invocation_id).await.unwrap();
    let events = serde_json::to_vec(&store.events(0, 1000).await.unwrap()).unwrap();
    let runtime = start(store).await;
    assert!(
        !runtime
            .dispatch_approved_write(request.clone())
            .await
            .unwrap()
    );
    runtime.shutdown().await.unwrap();
    assert_eq!(
        store.parked_approval(&request.invocation_id).await.unwrap(),
        before
    );
    assert_eq!(
        serde_json::to_vec(&store.events(0, 1000).await.unwrap()).unwrap(),
        events
    );
    assert_eq!(files(&dir.join("root")), observed);
    assert_eq!(
        store.recover().await.unwrap(),
        1,
        "only explicit recovery fences the killed run"
    );
    state(store, request, InvocationState::Unknown).await;
    let before = store.parked_approval(&request.invocation_id).await.unwrap();
    let entries = store
        .invocations(&before.approval.agent_id, 0, 100)
        .await
        .unwrap();
    let effect = entries
        .iter()
        .find(|entry| entry.intent.id == request.invocation_id)
        .unwrap();
    assert_eq!(effect.state, InvocationState::Unknown);
    assert!(
        !effect
            .evidence
            .as_deref()
            .is_some_and(|e| e.starts_with("late successful")),
        "no fabricated success observation after crash"
    );
    let events = serde_json::to_vec(&store.events(0, 1000).await.unwrap()).unwrap();
    let runtime = start(store).await;
    assert!(
        !runtime
            .dispatch_approved_write(request.clone())
            .await
            .unwrap()
    );
    runtime.shutdown().await.unwrap();
    assert_eq!(
        store.parked_approval(&request.invocation_id).await.unwrap(),
        before
    );
    assert_eq!(
        serde_json::to_vec(&store.events(0, 1000).await.unwrap()).unwrap(),
        events
    );
    assert_eq!(
        files(&dir.join("root")),
        observed,
        "manual inspection leftovers stay untouched"
    );
}

async fn drain_fence(dir: &Path, store: &Store, request: ApprovalRequest, mode: &str) {
    let second = store
        .parked_approval("second effect")
        .await
        .unwrap()
        .approval
        .request;
    let agent = store
        .approval(&request.invocation_id)
        .await
        .unwrap()
        .agent_id;
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (stage_tx, stage_rx) = tokio::sync::oneshot::channel();
    let (cleanup_tx, cleanup_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let timed_out = Arc::new(AtomicBool::new(false));
    let cleanup_timeout = Arc::clone(&timed_out);
    let cleanup_dir = dir.to_path_buf();
    let h = host(WriteHooks {
        after_stage: Some(Box::pin(async move {
            entered_tx.send(()).unwrap();
            stage_rx.await.unwrap();
        })),
        on_cleanup: Some(Box::new(move || {
            signal(&cleanup_dir, "cleanup-ready");
            let _ = cleanup_tx.send(());
            // Bound the blocking gate even if cleanup regresses onto the single
            // executor thread: it must fail, not hang test/runtime destruction.
            if release_rx.recv_timeout(WAIT).is_err() {
                cleanup_timeout.store(true, Ordering::SeqCst);
            }
        })),
        ..WriteHooks::default()
    });
    let host_lifetime = Arc::downgrade(&h);
    let mut runtime = Some(
        Runtime::start_write_dispatch(store.clone(), config(), h)
            .await
            .unwrap(),
    );
    assert!(
        runtime
            .as_ref()
            .unwrap()
            .dispatch_approved_write(request.clone())
            .await
            .unwrap()
    );
    timeout(WAIT, entered_rx).await.unwrap().unwrap();
    staged(&dir.join("root"));
    state(store, &request, InvocationState::Started).await;
    assert!(
        !runtime
            .as_ref()
            .unwrap()
            .dispatch_approved_write(second.clone())
            .await
            .unwrap()
    );
    signal(dir, "stage-ready");
    barrier(dir, "stage-probed").await;
    let mut shutdown = None;
    match mode {
        "cancel" => {
            store
                .execute(
                    "cancel",
                    Command::Cancel {
                        target_id: agent.clone(),
                    },
                )
                .await
                .unwrap();
        }
        "revoke" => {
            store
                .set_effect_grant(&agent, EffectKind::Write, None)
                .await
                .unwrap();
        }
        "regrant" => {
            let epoch = store
                .effect_grant(&agent, EffectKind::Write)
                .await
                .unwrap()
                .epoch;
            store
                .set_effect_grant(&agent, EffectKind::Write, Some(&request.scope))
                .await
                .unwrap();
            assert_eq!(
                store
                    .effect_grant(&agent, EffectKind::Write)
                    .await
                    .unwrap()
                    .epoch,
                epoch + 1
            );
        }
        "shutdown" => {
            shutdown = Some(tokio::spawn(runtime.take().unwrap().shutdown()));
        }
        "drop" => {
            drop(runtime.take());
        }
        _ => unreachable!(),
    }
    until_state(store, &request, InvocationState::Unknown).await;
    assert_eq!(
        store.snapshot(&agent).await.unwrap().agent.state,
        if mode == "cancel" {
            AgentState::Cancelled
        } else {
            AgentState::NeedsAttention
        }
    );
    lease_retained(store).await;
    stage_tx.send(()).unwrap();
    timeout(WAIT, cleanup_rx).await.unwrap().unwrap();
    barrier(dir, "cleanup-probed").await;
    // Genuine Store+executor work progresses during blocking cleanup, but the
    // fenced effect still owns shared SQL root capacity. A child uses the separate
    // child class without weakening the retained root quota.
    let progress_store = store.clone();
    let progress_root = timeout(
        WAIT,
        tokio::spawn(async move {
            let other = ready_root(&progress_store, "cleanup-progress").await;
            assert!(
                progress_store
                    .claim_authorized(&other)
                    .await
                    .unwrap()
                    .is_none(),
                "fenced effect retains shared SQL root capacity until join"
            );
            let child = progress_store
                .execute(
                    "cleanup-progress-child",
                    Command::Spawn {
                        parent_id: other.clone(),
                        name: "cleanup-child".into(),
                        prompt: "work".into(),
                    },
                )
                .await
                .unwrap()
                .agent_id;
            let (work, _authority) = progress_store
                .claim_authorized(&child)
                .await
                .unwrap()
                .expect("independent child class still progresses");
            assert!(
                progress_store
                    .finish(&work, "independent cleanup progress", false)
                    .await
                    .unwrap()
            );
            assert_eq!(
                progress_store.snapshot(&child).await.unwrap().agent.state,
                AgentState::Idle
            );
            other
        }),
    )
    .await
    .unwrap()
    .unwrap();
    staged(&dir.join("root"));
    lease_retained(store).await;
    // Shutdown consumes, and Drop destroys, the old dispatch handle. Those modes
    // prove rejection before stop, lease denial during drain, and no replay after
    // joined cleanup; the three live-handle modes also submit during cleanup.
    if let Some(runtime) = &runtime {
        assert!(
            !runtime
                .dispatch_approved_write(second.clone())
                .await
                .unwrap(),
            "active and shared SQL capacity remain retained during cleanup"
        );
    }
    if let Some(shutdown) = &shutdown {
        assert!(!shutdown.is_finished());
    }
    assert!(host_lifetime.strong_count() > 0);
    state(store, &request, InvocationState::Unknown).await;
    state(store, &second, InvocationState::Intent).await;
    assert!(
        !timed_out.load(Ordering::SeqCst),
        "cleanup blocked the current-thread executor"
    );
    release_tx.send(()).unwrap();
    // The real host error is observed by the runtime only after cleanup joins.
    // Keep the cancel/revoke/regrant supervisor alive across this boundary so a
    // hypothetical deferred admission cannot be hidden by an early shutdown.
    timeout(WAIT, async {
        loop {
            let entries = store.invocations(&agent, 0, 100).await.unwrap();
            if entries.iter().any(|entry| {
                entry.intent.id == request.invocation_id
                    && entry
                        .evidence
                        .as_deref()
                        .is_some_and(|e| e.starts_with("late parked effect error"))
            }) {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(!timed_out.load(Ordering::SeqCst));
    assert_eq!(fs::read(dir.join("root/file")).unwrap(), b"before");
    assert_eq!(files(&dir.join("root")).len(), 1);
    state(store, &request, InvocationState::Unknown).await;
    state(store, &second, InvocationState::Intent).await;
    let runtime = match runtime {
        Some(runtime) => runtime,
        None => {
            if let Some(shutdown) = shutdown {
                timeout(WAIT, shutdown).await.unwrap().unwrap().unwrap();
            }
            // Drop has no public join handle. In this CURRENT-THREAD fixture, the
            // last concrete host Arc is owned by the supervisor. Its drop occurs
            // after workers join; there is no await between it and lease release.
            // Observe that barrier before ONE new start, never retry startup errors.
            timeout(WAIT, async {
                while host_lifetime.strong_count() != 0 {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            start(store).await
        }
    };
    // An explicit already-fenced request is a supervisor command/progress barrier,
    // not an arbitrary quiet-period sleep. The denied second request was not queued.
    assert!(
        !runtime
            .dispatch_approved_write(request.clone())
            .await
            .unwrap()
    );
    state(store, &second, InvocationState::Intent).await;
    let work = store
        .claim(&progress_root)
        .await
        .unwrap()
        .expect("joined cleanup released SQL root quota");
    assert!(
        store
            .finish(&work, "joined cleanup progress", false)
            .await
            .unwrap()
    );
    if matches!(mode, "cancel" | "revoke" | "regrant") {
        assert!(
            runtime
                .dispatch_approved_write(second.clone())
                .await
                .unwrap(),
            "only explicit resubmission starts the second real effect"
        );
        until_state(store, &second, InvocationState::Succeeded).await;
        assert_eq!(
            store
                .parked_approval(&second.invocation_id)
                .await
                .unwrap()
                .result
                .as_deref(),
            Some(r#"{"ok":true}"#)
        );
        assert_eq!(fs::read(dir.join("root/file")).unwrap(), b"after");
    }
    runtime.shutdown().await.unwrap();
    assert_eq!(host_lifetime.strong_count(), 0);
    state(store, &request, InvocationState::Unknown).await;
    if matches!(mode, "shutdown" | "drop") {
        state(store, &second, InvocationState::Intent).await;
    }
}
