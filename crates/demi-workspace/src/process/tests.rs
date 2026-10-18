//! Isolated real ELF helpers and canonical public Runtime/native composition.
use super::*;
use crate::registration;
use demi_core::process::ProcessTermination;
use demi_core::{
    AgentState, ApprovalDecision, Command, EffectClass, InvocationIntent, InvocationState,
    ProposedToolCall, Provider, ProviderRequest, ProviderResponse, ProviderSelection,
    ProviderUsage, Runtime, RuntimeConfig, ToolResult, TurnOutcome, TurnResult, Work,
};
use std::{
    fs,
    io::Write,
    os::{fd::AsRawFd, unix::fs::PermissionsExt},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{
    sync::{broadcast, mpsc},
    time::{sleep, timeout},
};

struct Fixture {
    dir: tempfile::TempDir,
    root: PathBuf,
    store: Store,
    scope: String,
    agent: String,
    policy: ProcessPolicyV1,
}
fn config() -> RuntimeConfig {
    RuntimeConfig {
        max_workers: 1,
        poll_interval: Duration::from_millis(2),
    }
}
fn policy(root: &Path, executable: &Path) -> ProcessPolicyV1 {
    ProcessPolicyV1 {
        version: 1,
        executables: vec![executable.to_str().unwrap().into()],
        path: vec![root.to_str().unwrap().into()],
        home: root.join("home").to_str().unwrap().into(),
        cargo_home: root.join("cache").to_str().unwrap().into(),
        tmpdir: root.join("tmp").to_str().unwrap().into(),
        authority: "same-user-unconfined".into(),
        network: "ambient-unrestricted".into(),
        output: "provider-context".into(),
    }
}
async fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    fixture_at(dir).await
}
async fn fixture_at(dir: tempfile::TempDir) -> Fixture {
    let root = dir.path().join("root");
    fs::create_dir(&root).unwrap();
    for name in ["home", "cache", "tmp"] {
        fs::create_dir(root.join(name)).unwrap();
    }
    fs::write(
        root.join(".demi-process-helper"),
        b"isolated-native-helper-v1",
    )
    .unwrap();
    let executable = root.join("elf");
    fs::copy(std::env::current_exe().unwrap(), &executable).unwrap();
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
    let store = Store::open(dir.path().join("db")).await.unwrap();
    let scope = registration::register(&store, &root, vec![])
        .await
        .unwrap()
        .scope;
    let agent = store
        .execute(
            "create",
            Command::CreateRoot {
                name: "process fixture".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    store
        .execute(
            "send",
            Command::Send {
                target_id: agent.clone(),
                source_id: None,
                text: "start".into(),
            },
        )
        .await
        .unwrap();
    registration::grant_process(&store, &agent, &scope)
        .await
        .unwrap();
    let policy = policy(&root, &executable);
    Fixture {
        dir,
        root,
        store,
        scope,
        agent,
        policy,
    }
}
fn args(f: &Fixture, helper: &str, timeout_ms: u32) -> ProcessArguments {
    ProcessArguments {
        executable: f.policy.executables[0].clone(),
        argv: vec![
            "--exact".into(),
            format!("process::tests::{helper}"),
            "--ignored".into(),
            "--nocapture".into(),
            "--test-threads=1".into(),
        ],
        timeout_ms,
    }
}
fn response(args: &ProcessArguments) -> ProviderResponse {
    ProviderResponse {
        text: "request exact process review".into(),
        response_id: None,
        usage: ProviderUsage {
            input_tokens: None,
            output_tokens: None,
            total_tokens: None,
        },
        tool_calls: vec![ProposedToolCall {
            id: "wire call independent !7".into(),
            name: OPERATION.into(),
            arguments_json: serde_json::to_string(args).unwrap(),
        }],
    }
}
async fn park(f: &Fixture, args: &ProcessArguments) -> ApprovalRequest {
    let (work, auth) = f.store.claim_authorized(&f.agent).await.unwrap().unwrap();
    let id = "unrelated provider invocation !29";
    f.store
        .prepare_provider_invocation(
            InvocationIntent {
                id: id.into(),
                run_id: work.run_id,
                agent_id: f.agent.clone(),
                generation: work.generation,
                class: EffectClass::ProviderBillable,
                version: "v1".into(),
                target: "offline".into(),
                scope: "provider".into(),
                policy: "explicit".into(),
                operation_fingerprint: "process fixture".into(),
                recipient_key: None,
                retry_of: None,
            },
            Some(ProviderSelection {
                provider: "offline".into(),
                model: "fixture".into(),
            }),
        )
        .await
        .unwrap();
    assert!(f.store.start_invocation(id).await.unwrap());
    let token = f
        .store
        .begin_approval_proposal(&auth, id, response(args), EffectKind::Process)
        .await
        .unwrap();
    let host = NativeProcessProposalHost::new(&f.scope, f.policy.clone()).unwrap();
    use demi_core::ApprovalProposalHost;
    let request = host.preflight(&f.store, &token).await.unwrap();
    supervisor_barrier("before_park");
    f.store
        .park_bound_approval_proposal(&token, request.clone())
        .await
        .unwrap();
    request
}
async fn until_state(store: &Store, agent: &str, state: AgentState) {
    timeout(Duration::from_secs(10), async {
        while store.snapshot(agent).await.unwrap().agent.state != state {
            sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .unwrap();
}
async fn dispatch(f: &Fixture, request: ApprovalRequest) -> ToolResult {
    f.store.approve_parked_approval(&request).await.unwrap();
    let runtime = Runtime::start_process_dispatch(
        f.store.clone(),
        config(),
        Arc::new(ApprovedNativeProcessHost),
    )
    .await
    .unwrap();
    assert!(
        runtime
            .dispatch_approved_process(request.clone())
            .await
            .unwrap()
    );
    until_state(&f.store, &f.agent, AgentState::Ready).await;
    runtime.shutdown().await.unwrap();
    assert_eq!(
        f.store
            .approval(&request.invocation_id)
            .await
            .unwrap()
            .invocation_state,
        InvocationState::Succeeded
    );
    let snap = f.store.snapshot(&f.agent).await.unwrap();
    snap.messages
        .iter()
        .rev()
        .find_map(|m| serde_json::from_str::<ToolResult>(&m.content).ok())
        .unwrap()
}
fn text(result: &ToolResult) -> String {
    serde_json::to_string(result).unwrap()
}
fn helper_guard() -> PathBuf {
    let root = std::env::current_dir().unwrap();
    assert_eq!(
        fs::read(root.join(".demi-process-helper")).unwrap(),
        b"isolated-native-helper-v1"
    );
    assert_eq!(
        std::env::var("HOME").unwrap(),
        root.join("home").to_str().unwrap()
    );
    root
}
#[test]
#[ignore = "private actual ELF entrypoint; requires isolated marker/cwd/env"]
fn helper_echo() {
    let root = helper_guard();
    let expected = environment(&policy(&root, &root.join("elf")));
    let actual: std::collections::BTreeMap<_, _> = std::env::vars().collect();
    assert_eq!(actual, expected.into_iter().collect());
    use std::io::Read as _;
    assert_eq!(std::io::stdin().read(&mut [0_u8; 1]).unwrap(), 0);
    unsafe {
        assert_eq!(libc::prctl(libc::PR_GET_NO_NEW_PRIVS, 0, 0, 0, 0), 1);
        let mut limit: libc::rlimit = std::mem::zeroed();
        assert_eq!(libc::getrlimit(libc::RLIMIT_CORE, &mut limit), 0);
        assert_eq!((limit.rlim_cur, limit.rlim_max), (0, 0));
        assert_eq!(libc::getrlimit(libc::RLIMIT_CPU, &mut limit), 0);
        assert_eq!((limit.rlim_cur, limit.rlim_max), (3, 4));
    }
    // Known descriptor selected by caller in a literal --skip value.
    if let Some(raw) =
        std::env::args().find_map(|v| v.strip_prefix("fd=").and_then(|v| v.parse::<i32>().ok()))
    {
        assert_eq!(unsafe { libc::fcntl(raw, libc::F_GETFD) }, -1);
        assert_eq!(
            std::io::Error::last_os_error().raw_os_error(),
            Some(libc::EBADF)
        );
    }
    assert!(std::env::args().any(|v| v == "literal ; $(not-a-shell) *\n"));
    fs::write(root.join("exec-marker"), b"exec").unwrap();
    std::io::stdout()
        .write_all(b"exact-env-cwd-fd-argv\xff\xfe\n")
        .unwrap();
    std::io::stderr().write_all(b"helper-stderr\n").unwrap();
}
#[test]
#[ignore = "private isolated helper"]
fn helper_zero() {
    assert_eq!(
        fs::read(".demi-process-helper").unwrap(),
        b"isolated-native-helper-v1"
    );
    fs::write("exec-marker", b"exec").unwrap();
}
#[test]
#[ignore = "private isolated helper"]
fn helper_nonzero() {
    helper_guard();
    std::process::exit(17);
}
#[test]
#[ignore = "private isolated helper"]
fn helper_signal() {
    helper_guard();
    unsafe {
        libc::raise(libc::SIGUSR1);
    }
}
#[test]
#[ignore = "private isolated helper"]
fn helper_pipes() {
    helper_guard();
    let thread = std::thread::spawn(|| {
        let bytes = [b'e'; 8192];
        for _ in 0..20 {
            std::io::stderr().write_all(&bytes).unwrap();
        }
    });
    let bytes = [0_u8; 8192];
    for _ in 0..20 {
        std::io::stdout().write_all(&bytes).unwrap();
    }
    thread.join().unwrap();
}
#[test]
#[ignore = "private isolated helper"]
fn helper_overflow() {
    helper_guard();
    let bytes = [b'x'; 8192];
    if std::env::args().any(|v| v == "overflow-stderr") {
        while std::io::stderr().write_all(&bytes).is_ok() {}
    } else {
        let other = std::env::args().any(|v| v == "overflow-both").then(|| {
            std::thread::spawn(|| {
                let bytes = [b'e'; 8192];
                while std::io::stderr().write_all(&bytes).is_ok() {}
            })
        });
        while std::io::stdout().write_all(&bytes).is_ok() {}
        if let Some(other) = other {
            other.join().unwrap();
        }
    }
}
#[test]
#[ignore = "private isolated helper"]
fn helper_wait() {
    helper_guard();
    unsafe {
        libc::signal(libc::SIGTERM, libc::SIG_IGN);
    }
    fs::write("running", b"ready").unwrap();
    loop {
        std::thread::park_timeout(Duration::from_millis(10));
    }
}
#[test]
#[ignore = "private isolated helper"]
#[allow(
    clippy::zombie_processes,
    reason = "intentional leader-exits fixture; native host kills its group; not descendant-reaping evidence"
)]
fn helper_leader_exits() {
    let root = helper_guard();
    let child = std::process::Command::new(root.join("elf"))
        .args([
            "--exact",
            "process::tests::helper_wait",
            "--ignored",
            "--nocapture",
        ])
        .stdin(std::process::Stdio::null())
        .spawn()
        .unwrap();
    fs::write("child-pid", child.id().to_string()).unwrap();
    // Marker ensures child's TERM-ignore setup has happened before leader exit.
    while !root.join("running").exists() {
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[tokio::test]
async fn strict_policy_and_canonical_environment() {
    let f = fixture().await;
    let encoded = serde_json::to_vec(&f.policy).unwrap();
    assert_eq!(ProcessPolicyV1::parse(&encoded).unwrap(), f.policy);
    for bad in [
        b"[]".as_slice(),
        b"{} {}",
        b"{\"version\":1,\"version\":1}",
        b"{\"version\":1,\"\\u0076ersion\":1}",
    ] {
        assert!(ProcessPolicyV1::parse(bad).is_err());
    }
    let path = f.dir.path().join("policy.json");
    fs::write(&path, &encoded).unwrap();
    assert_eq!(load_policy(&path).await.unwrap(), f.policy);
    assert!(load_policy(Path::new("relative")).await.is_err());
    fs::write(&path, vec![b' '; MAX_POLICY_BYTES + 1]).unwrap();
    assert!(load_policy(&path).await.is_err());
    let request = preflight(
        &f.store,
        &f.scope,
        "opaque effect id",
        &args(&f, "helper_zero", 1000),
        &f.policy,
    )
    .await
    .unwrap();
    for mutate in 0..5 {
        let mut forged = request.clone();
        let mut params = inspect(&forged).unwrap().parameters;
        match mutate {
            0 => params
                .env
                .push(("OPENAI_API_KEY".into(), "not-allowed".into())),
            1 => params.env[0].1 = "/wrong".into(),
            2 => params.required_acknowledgments.swap(0, 1),
            3 => params.limits_version = "future".into(),
            _ => params.timeout_ms = 300_001,
        }
        forged.parameters = serde_json::to_vec(&params).unwrap();
        assert!(inspect(&forged).is_err());
    }
    let mut wrong = f.policy.clone();
    wrong.path[0].push(':');
    assert!(wrong.validate().is_err());
    wrong = f.policy.clone();
    wrong.executables.push(wrong.executables[0].clone());
    assert!(wrong.validate().is_err());
    wrong = f.policy.clone();
    wrong.home = "/tmp".into();
    assert!(validate_policy(&f.store, &f.scope, &wrong).await.is_err());
    wrong = f.policy.clone();
    wrong.network = "no-network".into();
    assert!(wrong.validate().is_err());
}

#[tokio::test]
async fn rejects_symlink_special_script_privileged_and_changed_executable() {
    let f = fixture().await;
    let executable = Path::new(&f.policy.executables[0]);
    let regular = f.root.join("saved");
    fs::rename(executable, &regular).unwrap();
    std::os::unix::fs::symlink(&regular, executable).unwrap();
    assert!(
        validate_policy(&f.store, &f.scope, &f.policy)
            .await
            .is_err()
    );
    fs::remove_file(executable).unwrap();
    fs::write(executable, b"#!/bin/sh\nexit 0\n").unwrap();
    fs::set_permissions(executable, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(
        validate_policy(&f.store, &f.scope, &f.policy)
            .await
            .is_err()
    );
    fs::remove_file(executable).unwrap();
    fs::rename(&regular, executable).unwrap();
    fs::set_permissions(executable, fs::Permissions::from_mode(0o4700)).unwrap();
    assert!(
        validate_policy(&f.store, &f.scope, &f.policy)
            .await
            .is_err()
    );
    fs::set_permissions(executable, fs::Permissions::from_mode(0o700)).unwrap();
    let request = park(&f, &args(&f, "helper_zero", 2000)).await;
    fs::rename(executable, &regular).unwrap();
    fs::copy(&regular, executable).unwrap();
    assert!(
        model::revalidate_parked(&f.store, &request.invocation_id)
            .await
            .is_err()
    );
    fs::remove_file(executable).unwrap();
    let name = std::ffi::CString::new(executable.to_str().unwrap()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    assert!(
        validate_policy(&f.store, &f.scope, &f.policy)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn real_exact_argv_environment_cwd_and_unrelated_non_cloexec_fd() {
    let f = fixture().await;
    let fd = rustix::fs::open(
        f.root.join(".demi-process-helper"),
        rustix::fs::OFlags::RDONLY,
        rustix::fs::Mode::empty(),
    )
    .unwrap();
    assert!(
        !rustix::io::fcntl_getfd(&fd)
            .unwrap()
            .contains(rustix::io::FdFlags::CLOEXEC)
    );
    let mut arguments = args(&f, "helper_echo", 3000);
    arguments.argv.extend([
        "--skip".into(),
        format!("fd={}", fd.as_raw_fd()),
        "--skip".into(),
        "literal ; $(not-a-shell) *\n".into(),
    ]);
    let request = park(&f, &arguments).await;
    assert!(!f.root.join("exec-marker").exists());
    let result = dispatch(&f, request).await;
    let encoded = text(&result);
    assert!(encoded.contains("exact-env-cwd-fd-argv"));
    assert!(encoded.contains("helper-stderr"));
    assert!(encoded.contains("command_succeeded"));
    assert!(f.root.join("exec-marker").exists());
    assert!(!encoded.contains(&f.policy.home));
}

#[tokio::test]
async fn real_nonzero_signal_concurrent_pipes_and_output_limit() {
    for (helper, needle, mode) in [
        ("helper_nonzero", "17", "ordinary"),
        ("helper_signal", "signaled", "ordinary"),
        ("helper_pipes", "total_bytes", "ordinary"),
        ("helper_overflow", "output_limit", "ordinary"),
        ("helper_overflow", "output_limit", "overflow-stderr"),
        ("helper_overflow", "output_limit", "overflow-both"),
    ] {
        let f = fixture().await;
        let mut arguments = args(&f, helper, 5000);
        arguments.argv.extend(["--skip".into(), mode.into()]);
        let request = park(&f, &arguments).await;
        let result = dispatch(&f, request).await;
        assert!(
            text(&result).to_lowercase().contains(needle),
            "{helper}: {}",
            text(&result)
        );
        assert!(text(&result).len() <= 36 * 1024);
    }
}

#[tokio::test]
async fn real_timeout_term_ignored_kill_and_leader_exit_cleanup() {
    for helper in ["helper_wait", "helper_leader_exits"] {
        let f = fixture().await;
        let request = park(
            &f,
            &args(&f, helper, if helper == "helper_wait" { 100 } else { 3000 }),
        )
        .await;
        let result = dispatch(&f, request).await;
        if helper == "helper_wait" {
            assert!(text(&result).to_lowercase().contains("timed_out"));
        }
        if let Ok(pid) = fs::read_to_string(f.root.join("child-pid")) {
            let proc = PathBuf::from(format!("/proc/{}/stat", pid.trim()));
            // A killed non-child may remain an init-owned zombie briefly. It is
            // not running, and the adapter never claims descendant reaping.
            if let Ok(stat) = fs::read_to_string(proc) {
                assert_eq!(stat.split_whitespace().nth(2), Some("Z"));
            }
        }
    }
}

#[tokio::test]
async fn revoke_regrant_cancel_shutdown_stop_and_never_publish_output() {
    for fence in ["revoke", "regrant", "cancel", "shutdown"] {
        let f = fixture().await;
        let request = park(&f, &args(&f, "helper_wait", 10_000)).await;
        f.store.approve_parked_approval(&request).await.unwrap();
        let runtime = Runtime::start_process_dispatch(
            f.store.clone(),
            config(),
            Arc::new(ApprovedNativeProcessHost),
        )
        .await
        .unwrap();
        assert!(
            runtime
                .dispatch_approved_process(request.clone())
                .await
                .unwrap()
        );
        timeout(Duration::from_secs(5), async {
            while !f.root.join("running").exists() {
                sleep(Duration::from_millis(2)).await;
            }
        })
        .await
        .unwrap();
        match fence {
            "revoke" | "regrant" => f
                .store
                .set_effect_grant(
                    &f.agent,
                    EffectKind::Process,
                    if fence == "regrant" {
                        Some(&f.scope)
                    } else {
                        None
                    },
                )
                .await
                .unwrap(),
            "cancel" => {
                f.store
                    .execute(
                        "cancel",
                        Command::Cancel {
                            target_id: f.agent.clone(),
                        },
                    )
                    .await
                    .unwrap();
            }
            "shutdown" => {}
            _ => unreachable!(),
        }
        timeout(Duration::from_secs(5), runtime.shutdown())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            f.store
                .approval(&request.invocation_id)
                .await
                .unwrap()
                .invocation_state,
            InvocationState::Unknown
        );
        let snapshot = f.store.snapshot(&f.agent).await.unwrap();
        assert!(
            !snapshot
                .messages
                .iter()
                .any(|m| serde_json::from_str::<ToolResult>(&m.content).is_ok())
        );
    }
}

#[tokio::test]
async fn read_and_write_mutations_do_not_fence_process_epoch() {
    let f = fixture().await;
    let request = park(&f, &args(&f, "helper_zero", 3000)).await;
    let before = f
        .store
        .effect_grant(&f.agent, EffectKind::Process)
        .await
        .unwrap();
    f.store
        .set_effect_grant(&f.agent, EffectKind::Write, Some(&f.scope))
        .await
        .unwrap();
    f.store
        .set_workspace_grant(&f.agent, Some(&f.scope))
        .await
        .unwrap();
    let after = f
        .store
        .effect_grant(&f.agent, EffectKind::Process)
        .await
        .unwrap();
    assert_eq!(before, after);
    let result = dispatch(&f, request).await;
    assert!(result.text.contains("\"command_succeeded\":true"));
}

#[tokio::test]
async fn direct_exec_foreign_elf_never_reaches_std_shell_fallback() {
    use std::os::unix::process::CommandExt;
    let f = fixture().await;
    let executable = Path::new(&f.policy.executables[0]);
    // ELF64 little-endian ET_EXEC for foreign architecture, deliberately without
    // shell metacharacters in the binary header. This passes ELF preflight but
    // the kernel must reject its architecture/header with ENOEXEC.
    let mut elf = vec![0_u8; 64];
    elf[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
    elf[16] = 2;
    // EM_BPF is a real non-native ELF machine without an ambient qemu binfmt
    // handler. Ordinary foreign CPU machines can invoke host-registered qemu
    // instead of returning ENOEXEC, so do not mistake them for this fixture.
    elf[18] = 247;
    elf[20] = 1; // ELF e_version
    elf[52] = 64; // ELF64 header size
    elf.extend_from_slice(b"\necho fallback > shell-sentinel\n");
    fs::write(executable, &elf).unwrap();
    // Exercise std's prohibited execvp fallback control. Bash rejects ELF magic
    // itself here, so a positive sentinel witness is explicitly not claimed.
    let mut control = std::process::Command::new(executable);
    control
        .current_dir(&f.root)
        .env_clear()
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    // Force std's fork/execvp route, not posix_spawn's no-fallback fast path.
    unsafe {
        control.pre_exec(|| Ok(()));
    }
    let result = control.status().unwrap();
    if result.success() {
        assert!(f.root.join("shell-sentinel").exists());
        fs::remove_file(f.root.join("shell-sentinel")).unwrap();
    } else {
        // Host-specific evidence limitation, not executor fallback: this host's
        // /bin/sh is Bash, which rejects ELF magic before interpreting payload.
        // No positive fallback-sentinel witness is claimed on such a host.
        assert!(matches!(result.code(), Some(126 | 255)));
        assert!(!f.root.join("shell-sentinel").exists());
    }
    let request = park(
        &f,
        &ProcessArguments {
            executable: executable.to_str().unwrap().into(),
            argv: vec![],
            timeout_ms: 2000,
        },
    )
    .await;
    // Independent direct-exec kernel control verifies the fixture's ENOEXEC,
    // rather than inferring it from a safe adapter error.
    let file = fs::File::open(executable).unwrap();
    let fd = file.as_raw_fd();
    let argv = [c"foreign".as_ptr() as usize, 0];
    let envp = [0_usize];
    let mut direct = std::process::Command::new(executable);
    unsafe {
        direct.pre_exec(move || {
            libc::execveat(
                fd,
                c"".as_ptr(),
                argv.as_ptr().cast(),
                envp.as_ptr().cast(),
                libc::AT_EMPTY_PATH,
            );
            Err(std::io::Error::last_os_error())
        });
    }
    assert_eq!(
        direct.spawn().unwrap_err().raw_os_error(),
        Some(libc::ENOEXEC)
    );
    f.store.approve_parked_approval(&request).await.unwrap();
    let runtime = Runtime::start_process_dispatch(
        f.store.clone(),
        config(),
        Arc::new(ApprovedNativeProcessHost),
    )
    .await
    .unwrap();
    assert!(
        runtime
            .dispatch_approved_process(request.clone())
            .await
            .unwrap()
    );
    until_state(&f.store, &f.agent, AgentState::NeedsAttention).await;
    runtime.shutdown().await.unwrap();
    assert_eq!(
        f.store
            .approval(&request.invocation_id)
            .await
            .unwrap()
            .invocation_state,
        InvocationState::Unknown
    );
    assert!(!f.root.join("shell-sentinel").exists());
    assert!(
        !f.store
            .snapshot(&f.agent)
            .await
            .unwrap()
            .messages
            .iter()
            .any(|m| serde_json::from_str::<ToolResult>(&m.content).is_ok())
    );
}

pub(super) fn inject_monitor_error() -> bool {
    std::env::var("DEMI_PROCESS_TEST_PARENT")
        .is_ok_and(|path| Path::new(&path).join("inject-monitor-error").exists())
}
fn supervisor_barrier(stage: &str) {
    if std::env::var("DEMI_PROCESS_TEST_STAGE").as_deref() == Ok(stage)
        && let Ok(path) = std::env::var("DEMI_PROCESS_TEST_BARRIER")
    {
        fs::write(path, b"ready").unwrap();
        loop {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}
#[test]
#[ignore = "private subprocess supervisor, requires an isolated parent fixture"]
fn crash_supervisor() {
    let parent = PathBuf::from(std::env::var("DEMI_PROCESS_TEST_PARENT").unwrap());
    assert_eq!(
        fs::read(parent.join("guard")).unwrap(),
        b"isolated-supervisor-v1"
    );
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let f = fixture_at(tempfile::tempdir_in(&parent).unwrap()).await;
        fs::write(
            parent.join("meta"),
            serde_json::to_vec(&(f.dir.path().join("db"), &f.agent, &f.root)).unwrap(),
        )
        .unwrap();
        let action = std::env::var("DEMI_PROCESS_TEST_ACTION").unwrap_or_default();
        let request = park(
            &f,
            &args(
                &f,
                if action == "monitor" {
                    "helper_wait"
                } else {
                    "helper_zero"
                },
                10_000,
            ),
        )
        .await;
        fs::write(
            parent.join("request"),
            serde_json::to_vec(&request).unwrap(),
        )
        .unwrap();
        supervisor_barrier("pending");
        f.store.approve_parked_approval(&request).await.unwrap();
        supervisor_barrier("approved");
        let runtime = Runtime::start_process_dispatch(
            f.store.clone(),
            config(),
            Arc::new(ApprovedNativeProcessHost),
        )
        .await
        .unwrap();
        assert!(
            runtime
                .dispatch_approved_process(request.clone())
                .await
                .unwrap()
        );
        if action == "lease" {
            await_file(&parent.join("barrier")).await;
            assert_eq!(
                f.store.snapshot(&f.agent).await.unwrap().agent.state,
                AgentState::Running
            );
            let error = Store::open(f.dir.path().join("db"))
                .await
                .err()
                .expect("Store lock must remain held");
            assert!(matches!(
                error.downcast_ref::<std::fs::TryLockError>(),
                Some(std::fs::TryLockError::WouldBlock)
            ));
            assert!(
                Runtime::start_process_dispatch(
                    f.store.clone(),
                    config(),
                    Arc::new(ApprovedNativeProcessHost)
                )
                .await
                .is_err()
            );
            drop(runtime); // Must request stop but retain lease/capacity through join.
            assert!(
                Runtime::start_process_dispatch(
                    f.store.clone(),
                    config(),
                    Arc::new(ApprovedNativeProcessHost)
                )
                .await
                .is_err()
            );
            fs::write(parent.join("barrier.release"), b"release").unwrap();
            let next = timeout(Duration::from_secs(5), async {
                loop {
                    if let Ok(next) = Runtime::start_process_dispatch(
                        f.store.clone(),
                        config(),
                        Arc::new(ApprovedNativeProcessHost),
                    )
                    .await
                    {
                        break next;
                    }
                    sleep(Duration::from_millis(2)).await;
                }
            })
            .await
            .unwrap();
            next.shutdown().await.unwrap();
            assert_eq!(
                f.store
                    .approval(&request.invocation_id)
                    .await
                    .unwrap()
                    .invocation_state,
                InvocationState::Unknown
            );
            assert!(
                !f.store
                    .snapshot(&f.agent)
                    .await
                    .unwrap()
                    .messages
                    .iter()
                    .any(|m| serde_json::from_str::<ToolResult>(&m.content).is_ok())
            );
            fs::write(parent.join("done"), b"joined").unwrap();
            return;
        }
        if action == "monitor" {
            await_file(&f.root.join("running")).await;
            f.store
                .execute(
                    "deferred-monitor-input",
                    Command::Send {
                        target_id: f.agent.clone(),
                        source_id: None,
                        text: "deferred monitor input".into(),
                    },
                )
                .await
                .unwrap();
            let before = f.store.snapshot(&f.agent).await.unwrap();
            fs::write(
                parent.join("before-monitor"),
                serde_json::to_vec(&before).unwrap(),
            )
            .unwrap();
            fs::write(parent.join("inject-monitor-error"), b"simulate-store-error").unwrap();
        }
        if action == "monitor" || std::env::var("DEMI_PROCESS_TEST_PANIC").as_deref() == Ok("yes") {
            until_state(&f.store, &f.agent, AgentState::NeedsAttention).await;
        } else {
            until_state(&f.store, &f.agent, AgentState::Ready).await;
        }
        runtime.shutdown().await.unwrap();
        supervisor_barrier("committed");
        if action == "monitor" {
            // The enclosing parent TempDir still owns cleanup after reopen assertions.
            let _ = f.dir.keep();
        }
        fs::write(parent.join("done"), b"joined").unwrap();
    });
}
struct Supervisor(std::process::Child);
impl Drop for Supervisor {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
fn supervisor(parent: &Path, stage: &str, panic: bool) -> Supervisor {
    let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
    cmd.args([
        "--exact",
        "process::tests::crash_supervisor",
        "--ignored",
        "--nocapture",
    ])
    .env_clear()
    .env("DEMI_PROCESS_TEST_PARENT", parent)
    .env("DEMI_PROCESS_TEST_STAGE", stage)
    .stdin(std::process::Stdio::null())
    .stdout(std::process::Stdio::null())
    .stderr(std::process::Stdio::null());
    if stage == "lease" {
        cmd.env("DEMI_PROCESS_TEST_ACTION", "lease")
            .env("DEMI_PROCESS_TEST_STAGE", "before_reap");
    } else if stage == "monitor" {
        cmd.env("DEMI_PROCESS_TEST_ACTION", "monitor")
            .env("DEMI_PROCESS_TEST_STAGE", "disabled");
    }
    if panic {
        cmd.env("DEMI_PROCESS_TEST_PANIC", "yes");
    } else {
        cmd.env("DEMI_PROCESS_TEST_BARRIER", parent.join("barrier"));
    }
    Supervisor(cmd.spawn().unwrap())
}
async fn await_file(path: &Path) {
    timeout(Duration::from_secs(15), async {
        while !path.exists() {
            sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .unwrap();
}
#[tokio::test]
async fn sigkill_internal_spawn_exit_and_parked_recovery_never_replays() {
    for stage in [
        "before_park",
        "pending",
        "approved",
        "before_spawn",
        "spawn",
        "exit",
        "committed",
    ] {
        let parent = tempfile::tempdir().unwrap();
        fs::write(parent.path().join("guard"), b"isolated-supervisor-v1").unwrap();
        let mut supervisor = supervisor(parent.path(), stage, false);
        await_file(&parent.path().join("barrier")).await;
        let (db, agent, root): (PathBuf, String, PathBuf) =
            serde_json::from_slice(&fs::read(parent.path().join("meta")).unwrap()).unwrap();
        if stage == "spawn" {
            await_file(&root.join("exec-marker")).await;
        }
        // True supervisor SIGKILL; helper_zero is finite and has no children.
        supervisor.0.kill().unwrap();
        supervisor.0.wait().unwrap();
        let store = Store::open(&db).await.unwrap();
        store.recover().await.unwrap();
        if stage == "before_park" {
            assert!(
                store
                    .invocations(&agent, 0, 100)
                    .await
                    .unwrap()
                    .iter()
                    .all(|v| v.intent.class == EffectClass::ProviderBillable)
            );
            assert!(!root.join("exec-marker").exists());
            continue;
        }
        let request: ApprovalRequest =
            serde_json::from_slice(&fs::read(parent.path().join("request")).unwrap()).unwrap();
        let approval = store.approval(&request.invocation_id).await.unwrap();
        assert_eq!(approval.request, request);
        match stage {
            "pending" | "approved" => {
                assert_eq!(approval.invocation_state, InvocationState::Intent);
                assert_eq!(
                    approval.decision,
                    if stage == "pending" {
                        None
                    } else {
                        Some(ApprovalDecision::Approved)
                    }
                );
                assert_eq!(
                    store.snapshot(&agent).await.unwrap().agent.state,
                    AgentState::WaitingApproval
                );
                assert!(!root.join("exec-marker").exists());
                if stage == "pending" {
                    store.approve_parked_approval(&request).await.unwrap();
                }
                let runtime = Runtime::start_process_dispatch(
                    store.clone(),
                    config(),
                    Arc::new(ApprovedNativeProcessHost),
                )
                .await
                .unwrap();
                assert!(
                    runtime
                        .dispatch_approved_process(request.clone())
                        .await
                        .unwrap()
                );
                until_state(&store, &agent, AgentState::Ready).await;
                runtime.shutdown().await.unwrap();
            }
            "committed" => assert_eq!(approval.invocation_state, InvocationState::Succeeded),
            _ => {
                assert_eq!(approval.invocation_state, InvocationState::Unknown);
                assert!(
                    !store
                        .snapshot(&agent)
                        .await
                        .unwrap()
                        .messages
                        .iter()
                        .any(|m| serde_json::from_str::<ToolResult>(&m.content).is_ok())
                );
                let runtime = Runtime::start_process_dispatch(
                    store.clone(),
                    config(),
                    Arc::new(ApprovedNativeProcessHost),
                )
                .await
                .unwrap();
                assert!(!matches!(
                    runtime.dispatch_approved_process(request).await,
                    Ok(true)
                ));
                runtime.shutdown().await.unwrap();
            }
        }
    }
}
#[tokio::test]
async fn worker_panic_guard_kills_reaps_and_joins_before_unknown() {
    let parent = tempfile::tempdir().unwrap();
    fs::write(parent.path().join("guard"), b"isolated-supervisor-v1").unwrap();
    let mut supervisor = supervisor(parent.path(), "spawn", true);
    await_file(&parent.path().join("done")).await;
    timeout(Duration::from_secs(5), async {
        loop {
            if let Some(status) = supervisor.0.try_wait().unwrap() {
                assert!(status.success());
                break;
            }
            sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn blocked_reap_drop_retains_store_lease_and_monitor_error_joins() {
    for stage in ["lease", "monitor"] {
        let parent = tempfile::tempdir().unwrap();
        fs::write(parent.path().join("guard"), b"isolated-supervisor-v1").unwrap();
        let mut child = supervisor(parent.path(), stage, false);
        await_file(&parent.path().join("done")).await;
        timeout(Duration::from_secs(5), async {
            loop {
                if let Some(status) = child.0.try_wait().unwrap() {
                    assert!(status.success());
                    break;
                }
                sleep(Duration::from_millis(2)).await;
            }
        })
        .await
        .unwrap();
        if stage == "monitor" {
            let (db, agent, _): (PathBuf, String, PathBuf) =
                serde_json::from_slice(&fs::read(parent.path().join("meta")).unwrap()).unwrap();
            let request: ApprovalRequest =
                serde_json::from_slice(&fs::read(parent.path().join("request")).unwrap()).unwrap();
            let before: demi_core::Snapshot =
                serde_json::from_slice(&fs::read(parent.path().join("before-monitor")).unwrap())
                    .unwrap();
            let store = Store::open(&db).await.unwrap();
            let inv = store
                .invocations(&agent, 0, 100)
                .await
                .unwrap()
                .into_iter()
                .find(|i| i.intent.id == request.invocation_id)
                .unwrap();
            assert_eq!(inv.state, InvocationState::Unknown);
            assert_eq!(
                inv.evidence.as_deref(),
                Some(
                    "late successful process observation after fence; execution observed, not command success"
                )
            );
            for resolution in [
                demi_core::Resolution::NotStarted,
                demi_core::Resolution::Failed,
            ] {
                assert!(
                    store
                        .reconcile_invocation(&request.invocation_id, resolution, "owner evidence")
                        .await
                        .is_err()
                );
            }
            let after = store.snapshot(&agent).await.unwrap();
            assert_eq!(after.agent.state, AgentState::NeedsAttention);
            assert!(
                store
                    .parked_approval(&request.invocation_id)
                    .await
                    .unwrap()
                    .result
                    .is_none()
            );
            assert_eq!(
                serde_json::to_value(&after.messages).unwrap(),
                serde_json::to_value(&before.messages).unwrap()
            );
            assert_eq!(
                serde_json::to_value(&after.mailbox).unwrap(),
                serde_json::to_value(&before.mailbox).unwrap()
            );
            for marker in ["exact-env-cwd-fd-argv", "helper-stderr"] {
                assert!(store.search(&agent, marker, 100).await.unwrap().is_empty());
                assert!(
                    !serde_json::to_string(&store.events(0, 1000).await.unwrap())
                        .unwrap()
                        .contains(marker)
                );
            }
        }
    }
}

/// Explicit offline workflow fixture: intentionally ignored unless the caller
/// selects an actual (not rustup-shim/symlink) toolchain directory. No caches or
/// credentials from the real Cargo home are read; package has no dependencies.
#[tokio::test]
#[ignore = "requires DEMI_PROCESS_TEST_TOOLCHAIN=/absolute/actual/toolchain/bin"]
async fn isolated_cargo_offline_locked_build_script_and_child_test() {
    let mut f = fixture().await;
    let toolchain = PathBuf::from(
        std::env::var("DEMI_PROCESS_TEST_TOOLCHAIN")
            .expect("explicit actual toolchain directory required"),
    );
    assert!(toolchain.is_absolute());
    f.policy.executables = vec![toolchain.join("cargo").to_str().unwrap().into()];
    f.policy.path = vec![toolchain.to_str().unwrap().into(), "/usr/bin".into()];
    fs::create_dir(f.root.join("src")).unwrap();
    fs::write(f.root.join("Cargo.toml"), "[package]\nname=\"native-process-fixture\"\nversion=\"0.1.0\"\nedition=\"2024\"\nbuild=\"build.rs\"\n").unwrap();
    fs::write(
        f.root.join("Cargo.lock"),
        "version = 4\n\n[[package]]\nname = \"native-process-fixture\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    fs::write(
        f.root.join("build.rs"),
        r#"fn main() {
        std::fs::write("build-script-marker", b"build").unwrap();
        assert!(std::process::Command::new("rustc").arg("--version").status().unwrap().success());
    }"#,
    )
    .unwrap();
    fs::write(f.root.join("src/lib.rs"), r#"
        #[test] fn fixture_test() {
            std::fs::write("test-marker", b"test").unwrap();
            assert!(std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "fixture_child", "--ignored", "--nocapture"])
                .status().unwrap().success());
        }
        #[test] #[ignore] fn fixture_child() { std::fs::write("test-child-marker", b"child").unwrap(); }
    "#).unwrap();
    let request = park(
        &f,
        &ProcessArguments {
            executable: f.policy.executables[0].clone(),
            argv: vec![
                "test".into(),
                "--offline".into(),
                "--locked".into(),
                "--".into(),
                "--nocapture".into(),
            ],
            timeout_ms: 30_000,
        },
    )
    .await;
    let result = dispatch(&f, request).await;
    let data: serde_json::Value = serde_json::from_str(&result.text).unwrap();
    assert_eq!(data["data"]["command_succeeded"], true);
    for marker in ["build-script-marker", "test-marker", "test-child-marker"] {
        assert!(f.root.join(marker).exists(), "{marker}");
    }
}

struct Offline {
    response: ProviderResponse,
    calls: AtomicUsize,
    requests: mpsc::UnboundedSender<ProviderRequest>,
}
#[async_trait::async_trait]
impl Provider for Offline {
    fn selection(&self) -> Option<ProviderSelection> {
        Some(ProviderSelection {
            provider: "offline".into(),
            model: "fixture".into(),
        })
    }
    async fn turn(&self, _: Work) -> Result<TurnOutcome> {
        unreachable!()
    }
    async fn turn_request(
        &self,
        _: Work,
        request: Option<ProviderRequest>,
        _: broadcast::Sender<demi_core::ProviderProgress>,
    ) -> std::result::Result<TurnResult, demi_core::ProviderFailure> {
        let request = request.unwrap();
        self.requests.send(request).unwrap();
        let mut response = self.response.clone();
        if self.calls.fetch_add(1, Ordering::SeqCst) != 0 {
            response.tool_calls.clear();
            response.text = "finished observed test".into();
        }
        Ok(TurnResult {
            outcome: TurnOutcome::Reply(response.text.clone()),
            response: Some(response),
        })
    }
}
#[tokio::test]
async fn genuine_runtime_proposal_native_dispatch_and_exact_followup() {
    let f = fixture().await;
    let (tx, mut rx) = mpsc::unbounded_channel();
    let provider = Arc::new(Offline {
        response: response(&args(&f, "helper_zero", 3000)),
        calls: AtomicUsize::new(0),
        requests: tx,
    });
    let host = Arc::new(
        NativeProcessProposalHost::new(&f.scope, f.policy.clone())
            .unwrap()
            .with_advertisement(),
    );
    let runtime = Runtime::start_with_process_proposals(
        f.store.clone(),
        provider.clone(),
        config(),
        None,
        None,
        host,
    )
    .await
    .unwrap();
    let first = timeout(Duration::from_secs(5), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        first.tools.iter().filter(|v| v.name == OPERATION).count(),
        1
    );
    until_state(&f.store, &f.agent, AgentState::WaitingApproval).await;
    runtime.shutdown().await.unwrap();
    let effects = f.store.invocations(&f.agent, 0, 100).await.unwrap();
    let effect = effects
        .iter()
        .find(|v| v.intent.class == EffectClass::Unsafe)
        .unwrap();
    let request = model::revalidate_parked(&f.store, &effect.intent.id)
        .await
        .unwrap()
        .request;
    assert_eq!(
        f.store
            .approval(&request.invocation_id)
            .await
            .unwrap()
            .decision,
        None
    );
    assert!(!f.root.join("exec-marker").exists());
    dispatch(&f, request).await;
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
    let runtime = Runtime::start(f.store.clone(), provider, config())
        .await
        .unwrap();
    let followup = timeout(Duration::from_secs(5), rx.recv())
        .await
        .unwrap()
        .unwrap();
    let encoded = serde_json::to_string(&followup).unwrap();
    assert!(encoded.contains("wire call independent !7") && encoded.contains("command_succeeded"));
    assert!(!encoded.contains("registration_descriptor") && !encoded.contains(&f.policy.home));
    runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn startup_failure_order_and_independent_grants() {
    let f = fixture().await;
    let count = AtomicUsize::new(0);
    let make = || -> Result<Arc<dyn Provider>> {
        count.fetch_add(1, Ordering::SeqCst);
        Ok(Arc::new(demi_core::ScriptedProvider::new(Duration::ZERO)))
    };
    assert!(
        crate::startup::prepare_with_process(
            &f.store,
            Some("different-id"),
            None,
            Some((&f.scope, &f.policy)),
            make
        )
        .await
        .is_err()
    );
    assert_eq!(count.load(Ordering::SeqCst), 0);
    let mut wrong = f.policy.clone();
    wrong.home = "/tmp".into();
    assert!(
        crate::startup::prepare_with_process(&f.store, None, None, Some((&f.scope, &wrong)), make)
            .await
            .is_err()
    );
    assert_eq!(count.load(Ordering::SeqCst), 0);
    let prepared = crate::startup::prepare_with_process(
        &f.store,
        None,
        None,
        Some((&f.scope, &f.policy)),
        make,
    )
    .await
    .unwrap();
    assert!(
        prepared.startup.read_host.is_none()
            && prepared.startup.write_proposal_host.is_none()
            && prepared.process_proposal_host.is_some()
    );
    assert_eq!(count.load(Ordering::SeqCst), 1);
    assert_eq!(
        f.store
            .effect_grant(&f.agent, EffectKind::Write)
            .await
            .unwrap()
            .scope,
        None
    );
}

#[tokio::test]
async fn pinned_executable_and_cwd_survive_path_replacement_without_reopening() {
    let f = fixture().await;
    let request = preflight(
        &f.store,
        &f.scope,
        "pin race",
        &args(&f, "helper_zero", 3000),
        &f.policy,
    )
    .await
    .unwrap();
    let review = inspect(&request).unwrap();
    let reg = f.store.registered_workspace(&f.scope).await.unwrap();
    let pinned = linux::prepare_review(&reg, &review).unwrap();
    let moved = f.dir.path().join("moved");
    fs::rename(&f.root, &moved).unwrap();
    fs::create_dir(&f.root).unwrap();
    fs::write(f.root.join("elf"), b"not executable").unwrap();
    // helper_zero's guard deliberately uses policy HOME and marker only; it does
    // not require HOME paths to remain reachable after the approved cwd is pinned.
    let result = tokio::task::spawn_blocking(move || linux::execute(pinned, &review, || false))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(result.termination, ProcessTermination::Exited { code: 0 });
    assert!(moved.join("exec-marker").exists());
    assert!(!f.root.join("exec-marker").exists());
}
