//! Linux pinned execution. All unsafe code is adapter-local; no fork framework.
use super::*;
use crate::registration;
use demi_core::{
    process::{ProcessStream, ProcessTermination},
    store::WorkspaceRegistration,
};
use rustix::fs::{self, AtFlags, Mode, OFlags, ResolveFlags, StatxFlags};
use std::{
    collections::VecDeque,
    ffi::CString,
    fs::File,
    io::{self, Read},
    os::{
        fd::{AsRawFd, OwnedFd},
        unix::{fs::FileExt, process::CommandExt},
    },
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

const HALF: usize = 2048;
const OUTPUT_LIMIT: u64 = 1_048_576;
const SATURATED: u64 = OUTPUT_LIMIT + 1;
const POLL: Duration = Duration::from_millis(25);
const TERM_GRACE: Duration = Duration::from_millis(250);
const DRAIN: Duration = Duration::from_millis(1000);

pub(super) struct Prepared {
    root: OwnedFd,
    executable: File,
    pub identity: ExecutableIdentityV1,
}

fn open_path(path: &str, directory: bool) -> Result<OwnedFd> {
    ensure!(absolute(path, 1024), "invalid process path");
    let mut flags = OFlags::PATH | OFlags::CLOEXEC;
    if directory {
        flags |= OFlags::DIRECTORY;
    }
    fs::openat2(
        fs::CWD,
        path,
        flags,
        Mode::empty(),
        ResolveFlags::NO_SYMLINKS,
    )
    .map_err(|_| denied())
}

pub(super) fn load_policy(path: &Path) -> Result<ProcessPolicyV1> {
    let path = path.to_str().ok_or_else(denied)?;
    let pinned = open_path(path, false)?;
    let file = reopen_regular(pinned)?;
    ensure!(
        file.metadata()?.len() <= MAX_POLICY_BYTES as u64,
        "invalid process policy"
    );
    let mut bytes = Vec::new();
    file.take(MAX_POLICY_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    ProcessPolicyV1::parse(&bytes)
}

fn reopen_regular(pinned: OwnedFd) -> Result<File> {
    let stat = fs::fstat(&pinned)?;
    ensure!(
        fs::FileType::from_raw_mode(stat.st_mode) == fs::FileType::RegularFile,
        "not regular"
    );
    let proc = fs::open(
        "/proc/self/fd",
        OFlags::PATH | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    crate::require_procfs(&proc)?;
    let reopened = fs::openat(
        &proc,
        pinned.as_raw_fd().to_string(),
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK,
        Mode::empty(),
    )?;
    let actual = fs::fstat(&reopened)?;
    ensure!(
        stat.st_dev == actual.st_dev
            && stat.st_ino == actual.st_ino
            && stat.st_mode == actual.st_mode,
        "inode changed"
    );
    Ok(File::from(reopened))
}
fn executable(path: &str, boot: &str) -> Result<(File, ExecutableIdentityV1)> {
    let file = reopen_regular(open_path(path, false)?)?;
    let required = StatxFlags::TYPE
        | StatxFlags::MODE
        | StatxFlags::UID
        | StatxFlags::GID
        | StatxFlags::INO
        | StatxFlags::SIZE
        | StatxFlags::MTIME
        | StatxFlags::CTIME
        | StatxFlags::BTIME
        | StatxFlags::MNT_ID;
    let st = fs::statx(
        &file,
        "",
        AtFlags::EMPTY_PATH | AtFlags::SYMLINK_NOFOLLOW,
        required,
    )?;
    ensure!(
        registration::supported_identity(
            st.stx_mask,
            required.bits(),
            st.stx_ino,
            st.stx_mnt_id,
            st.stx_btime.tv_sec,
            st.stx_btime.tv_nsec
        ) && st.stx_mode & 0o170000 == 0o100000
            && st.stx_mode & 0o6000 == 0
            && st.stx_mode & 0o111 != 0,
        "invalid executable"
    );
    // ENODATA alone proves the capability attribute is absent. Unsupported or
    // inaccessible security metadata is not silently interpreted as no privilege.
    let mut cap = [0_u8; 256];
    ensure!(
        matches!(
            fs::fgetxattr(&file, "security.capability", &mut cap),
            Err(rustix::io::Errno::NODATA)
        ),
        "capability metadata unavailable"
    );
    let mut elf = [0_u8; 16];
    ensure!(
        file.read_at(&mut elf, 0)? == 16
            && &elf[..4] == b"\x7fELF"
            && matches!(elf[4], 1 | 2)
            && matches!(elf[5], 1 | 2)
            && elf[6] == 1,
        "unsupported executable"
    );
    let identity = ExecutableIdentityV1 {
        boot: boot.into(),
        dev_major: st.stx_dev_major,
        dev_minor: st.stx_dev_minor,
        mount: st.stx_mnt_id,
        inode: st.stx_ino,
        birth_seconds: st.stx_btime.tv_sec,
        birth_nanos: st.stx_btime.tv_nsec,
        size: st.stx_size,
        mtime_seconds: st.stx_mtime.tv_sec,
        mtime_nanos: st.stx_mtime.tv_nsec,
        ctime_seconds: st.stx_ctime.tv_sec,
        ctime_nanos: st.stx_ctime.tv_nsec,
        owner: st.stx_uid,
        group: st.stx_gid,
        mode: st.stx_mode.into(),
        elf: true,
        file_capabilities_absent: true,
    };
    Ok((file, identity))
}
fn capabilities() -> Result<()> {
    ensure!(
        !rustix::process::geteuid().is_root(),
        "root process unsupported"
    );
    // Automatic or external SIGCHLD reaping would release the leader's PID
    // before our last group signal. Unsupported caller dispositions fail closed.
    // SAFETY: sigaction writes one initialized, correctly sized output structure.
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        ensure!(
            libc::sigaction(libc::SIGCHLD, std::ptr::null(), &mut action) == 0
                && action.sa_sigaction == libc::SIG_DFL
                && action.sa_flags & libc::SA_NOCLDWAIT == 0,
            "child ownership unavailable"
        );
    }
    // Probe without mutating caller descriptors/privileges. A range containing
    // no possible descriptor still validates the CLOEXEC flag and kernel syscall.
    // SAFETY: these Linux syscalls take no userspace pointers here.
    unsafe {
        ensure!(
            libc::prctl(libc::PR_GET_NO_NEW_PRIVS, 0, 0, 0, 0) >= 0,
            "no_new_privs unsupported"
        );
        ensure!(
            libc::close_range(u32::MAX, u32::MAX, libc::CLOSE_RANGE_CLOEXEC as i32) == 0,
            "descriptor sweep unsupported"
        );
    }
    // ECHILD is expected, but EINVAL/ENOSYS would mean required NOWAIT is absent.
    let own = rustix::process::getpid();
    ensure!(
        matches!(
            rustix::process::waitid(
                rustix::process::WaitId::Pid(own),
                rustix::process::WaitIdOptions::EXITED
                    | rustix::process::WaitIdOptions::NOWAIT
                    | rustix::process::WaitIdOptions::NOHANG
            ),
            Err(rustix::io::Errno::CHILD)
        ),
        "non-reaping wait unsupported"
    );
    Ok(())
}
pub(super) fn prepare(
    reg: &WorkspaceRegistration,
    policy: &ProcessPolicyV1,
    target: &str,
) -> Result<Prepared> {
    policy.validate()?;
    capabilities()?;
    ensure!(
        policy.executables.iter().any(|p| p == target),
        "not allowlisted"
    );
    let checked = registration::checked(reg.clone())?;
    let root = checked.edit_writer_root()?;
    // A lexical relative spelling only chooses components for pinned openat2.
    // It is not a prefix-based containment check: NO_XDEV/BENEATH/NO_SYMLINKS
    // enforce containment using the freshly reconstructed root handle.
    for path in [&policy.home, &policy.cargo_home, &policy.tmpdir] {
        let relative = Path::new(path)
            .strip_prefix(&reg.root)
            .map_err(|_| denied())?;
        let relative = if relative.as_os_str().is_empty() {
            Path::new(".")
        } else {
            relative
        };
        fs::openat2(
            &root,
            relative,
            OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
            ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_XDEV,
        )?;
    }
    for directory in &policy.path {
        open_path(directory, true)?;
    }
    let boot = crate::Workspace::open(Path::new(&reg.root))?
        .root_identity()?
        .boot;
    let mut selected = None;
    for path in &policy.executables {
        let pinned = executable(path, &boot)?;
        if path == target {
            selected = Some(pinned);
        }
    }
    let (executable, identity) = selected.ok_or_else(denied)?;
    Ok(Prepared {
        root,
        executable,
        identity,
    })
}
pub(super) fn prepare_review(
    reg: &WorkspaceRegistration,
    review: &ProcessReview,
) -> Result<Prepared> {
    ensure!(
        reg.root == review.parameters.registration_root
            && reg.descriptor == review.parameters.registration_descriptor
            && reg.scope == review.request.scope,
        "process registration changed"
    );
    let prepared = prepare(reg, &review.parameters.policy, &review.request.target)?;
    ensure!(
        prepared.identity == review.parameters.executable_identity,
        "process executable changed"
    );
    Ok(prepared)
}

// Owned strings are never mutated after pointers are built. Command::spawn's
// synchronous pre_exec holds this allocation alive in both parent and child.
struct ExecVectors {
    _argv: Vec<CString>,
    _env: Vec<CString>,
    argv: Vec<*const libc::c_char>,
    env: Vec<*const libc::c_char>,
}
// SAFETY: immutable pointers address only this owner's stable CString allocations.
unsafe impl Send for ExecVectors {}
// SAFETY: concurrent access cannot mutate either the strings or pointer arrays.
unsafe impl Sync for ExecVectors {}
impl ExecVectors {
    fn new(review: &ProcessReview) -> Result<Self> {
        let argv: Vec<_> = std::iter::once(&review.request.target)
            .chain(review.parameters.argv.iter())
            .map(|s| CString::new(s.as_bytes()))
            .collect::<std::result::Result<_, _>>()?;
        let env: Vec<_> = review
            .parameters
            .env
            .iter()
            .map(|(k, v)| CString::new(format!("{k}={v}")))
            .collect::<std::result::Result<_, _>>()?;
        let mut argv_ptrs: Vec<_> = argv.iter().map(|s| s.as_ptr()).collect();
        argv_ptrs.push(std::ptr::null());
        let mut env_ptrs: Vec<_> = env.iter().map(|s| s.as_ptr()).collect();
        env_ptrs.push(std::ptr::null());
        Ok(Self {
            _argv: argv,
            _env: env,
            argv: argv_ptrs,
            env: env_ptrs,
        })
    }
    // This method, rather than directly capturing the fields, makes the pre_exec
    // closure capture the complete Send+Sync owner (and therefore string lifetimes).
    unsafe fn exec(&self, fd: i32) -> io::Result<()> {
        // SAFETY: caller runs after fork with a pinned regular ELF, prebuilt C
        // strings/pointer arrays and no other callbacks after this terminal call.
        unsafe {
            libc::execveat(
                fd,
                c"".as_ptr(),
                self.argv.as_ptr().cast(),
                self.env.as_ptr().cast(),
                libc::AT_EMPTY_PATH,
            );
        }
        // Mandatory Err: std must NEVER fall through to execvp/ENOEXEC /bin/sh.
        Err(io::Error::last_os_error())
    }
}

struct ChildGuard {
    child: Child,
    reaped: bool,
}
impl ChildGuard {
    fn signal(&self, signal: rustix::process::Signal) -> Result<()> {
        ensure!(!self.reaped, "child already reaped");
        let pid = rustix::process::Pid::from_raw(self.child.id() as i32).ok_or_else(denied)?;
        match rustix::process::kill_process_group(pid, signal) {
            Ok(()) | Err(rustix::io::Errno::SRCH) => Ok(()),
            Err(_) => Err(denied()),
        }
    }
    fn exited(&mut self) -> Result<bool> {
        let pid = rustix::process::Pid::from_raw(self.child.id() as i32).ok_or_else(denied)?;
        match rustix::process::waitid(
            rustix::process::WaitId::Pid(pid),
            rustix::process::WaitIdOptions::EXITED
                | rustix::process::WaitIdOptions::NOWAIT
                | rustix::process::WaitIdOptions::NOHANG,
        ) {
            Ok(status) => Ok(status.is_some()),
            Err(rustix::io::Errno::CHILD) => {
                // A caller-side reaper violated exclusive ownership. PID identity
                // is lost: report Unknown and NEVER signal that number again.
                self.reaped = true;
                Err(denied())
            }
            Err(_) => Err(denied()),
        }
    }
    fn reap(&mut self) -> Result<std::process::ExitStatus> {
        match self.child.wait() {
            Ok(status) => {
                self.reaped = true;
                Ok(status)
            }
            Err(error) => {
                if error.raw_os_error() == Some(libc::ECHILD) {
                    self.reaped = true;
                }
                Err(denied())
            }
        }
    }
}
impl Drop for ChildGuard {
    fn drop(&mut self) {
        if !self.reaped {
            // Panic/error cleanup remains on this joined blocking worker. Last
            // group signal always precedes reap, including normal early returns.
            let _ = self.signal(rustix::process::Signal::KILL);
            if self.child.wait().is_ok() {
                self.reaped = true;
            }
        }
    }
}
#[derive(Default)]
struct Capture {
    head: Vec<u8>,
    tail: VecDeque<u8>,
    count: u64,
}
impl Capture {
    fn push(&mut self, bytes: &[u8]) {
        self.count = self.count.saturating_add(bytes.len() as u64).min(SATURATED);
        let head_count = (HALF - self.head.len()).min(bytes.len());
        self.head.extend_from_slice(&bytes[..head_count]);
        for byte in &bytes[head_count..] {
            if self.tail.len() == HALF {
                self.tail.pop_front();
            }
            self.tail.push_back(*byte);
        }
    }
    fn finish(self) -> ProcessStream {
        ProcessStream {
            head: self.head,
            tail: self.tail.into(),
            total_bytes: self.count,
            count_saturated: self.count == SATURATED,
        }
    }
}
fn nonblock(fd: &impl std::os::fd::AsFd) -> Result<()> {
    fs::fcntl_setfl(fd, fs::fcntl_getfl(fd)? | OFlags::NONBLOCK)?;
    Ok(())
}
// At most one bounded read from each stream per poll; neither pipe can starve.
fn drain(reader: &mut impl Read, capture: &mut Capture, eof: &mut bool) -> Result<()> {
    if *eof {
        return Ok(());
    }
    let mut bytes = [0_u8; 16 * 1024];
    match reader.read(&mut bytes) {
        Ok(0) => *eof = true,
        Ok(count) => capture.push(&bytes[..count]),
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
            ) => {}
        Err(_) => return Err(denied()),
    }
    Ok(())
}

pub(super) fn execute(
    prepared: Prepared,
    review: &ProcessReview,
    stopped: impl Fn() -> bool,
) -> Result<ProcessObservation> {
    use std::os::unix::process::ExitStatusExt;
    ensure!(!stopped(), "process stopped");
    let vectors = ExecVectors::new(review)?;
    let mut command = Command::new(&review.request.target);
    command
        .args(&review.parameters.argv)
        .env_clear()
        .envs(review.parameters.env.iter().map(|(k, v)| (k, v)))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let root = prepared.root.as_raw_fd();
    let executable = prepared.executable.as_raw_fd();
    let cpu = u64::from(review.parameters.timeout_ms).div_ceil(1000);
    // FINAL callback. Nothing may register a later pre_exec callback. All data
    // is allocated above; only async-signal-safe syscalls occur below. Any error
    // travels through std's existing CLOEXEC spawn-error pipe, never logs/SQLite.
    unsafe {
        command.pre_exec(move || {
            let core = libc::rlimit {
                rlim_cur: 0,
                rlim_max: 0,
            };
            let cpu = libc::rlimit {
                rlim_cur: cpu as libc::rlim_t,
                rlim_max: (cpu + 1) as libc::rlim_t,
            };
            if libc::setpgid(0, 0) != 0
                || libc::fchdir(root) != 0
                || libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0
                || libc::setrlimit(libc::RLIMIT_CORE, &core) != 0
                || libc::setrlimit(libc::RLIMIT_CPU, &cpu) != 0
                || libc::close_range(3, u32::MAX, libc::CLOSE_RANGE_CLOEXEC as i32) != 0
            {
                return Err(io::Error::last_os_error());
            }
            vectors.exec(executable)
        });
    }
    #[cfg(test)]
    tests::hook("before_spawn");
    let began = Instant::now(); // spawn/setup counts against approved wall time.
    let child = command.spawn().map_err(|_| denied())?;
    let mut guard = ChildGuard {
        child,
        reaped: false,
    };
    #[cfg(test)]
    tests::hook("spawn");
    let mut stdout = guard.child.stdout.take().ok_or_else(denied)?;
    let mut stderr = guard.child.stderr.take().ok_or_else(denied)?;
    nonblock(&stdout)?;
    nonblock(&stderr)?;
    let mut out = Capture::default();
    let mut err = Capture::default();
    let mut out_eof = false;
    let mut err_eof = false;
    let mut reason = None;
    let mut stop_at = None;
    let mut killed = false;
    let mut cancelled = false;
    loop {
        drain(&mut stdout, &mut out, &mut out_eof)?;
        drain(&mut stderr, &mut err, &mut err_eof)?;
        let now = Instant::now();
        if stopped() {
            cancelled = true;
        }
        // Overflow wins an equal-poll timeout tie, but never replaces an earlier
        // stop reason. A durable fence always makes either result unpublishable.
        if reason.is_none() {
            if out.count.saturating_add(err.count) > OUTPUT_LIMIT {
                reason = Some(ProcessTermination::OutputLimit);
            } else if stop_at.is_none()
                && now.duration_since(began)
                    >= Duration::from_millis(review.parameters.timeout_ms.into())
            {
                reason = Some(ProcessTermination::TimedOut);
            }
        }
        let leader_exited = guard.exited()?;
        if stop_at.is_none() && (cancelled || reason.is_some() || leader_exited) {
            guard.signal(rustix::process::Signal::TERM)?;
            stop_at = Some(now);
        }
        if let Some(start) = stop_at {
            if !killed && now.duration_since(start) >= TERM_GRACE {
                guard.signal(rustix::process::Signal::KILL)?;
                killed = true;
            }
            if killed && leader_exited && out_eof && err_eof {
                break;
            }
            if now.duration_since(start) >= TERM_GRACE + DRAIN {
                // Drop closes readers and the guard KILLs before blocking reap.
                return Err(denied());
            }
        }
        use rustix::event::{PollFd, PollFlags, Timespec, poll};
        let mut fds = [
            PollFd::new(&stdout, PollFlags::IN),
            PollFd::new(&stderr, PollFlags::IN),
        ];
        let active = match (out_eof, err_eof) {
            (true, true) => &mut fds[..0],
            (true, false) => &mut fds[1..],
            (false, true) => &mut fds[..1],
            (false, false) => &mut fds[..],
        };
        let timeout = Timespec {
            tv_sec: 0,
            tv_nsec: POLL.as_nanos() as _,
        };
        match poll(active, Some(&timeout)) {
            Ok(_) | Err(rustix::io::Errno::INTR) => {}
            Err(_) => return Err(denied()),
        }
    }
    // No code may signal this numeric PID/PGID after this reap. The zombie leader
    // held its PID through the LAST group signal above, excluding PID reuse.
    #[cfg(test)]
    tests::hook("before_reap");
    let status = guard.reap()?;
    #[cfg(test)]
    tests::hook("exit");
    // Even a fenced stop can be completely observed. Runtime rejects its public
    // pair/output but retains monotonic evidence of execution under that fence.
    let termination = reason.unwrap_or_else(|| match status.code() {
        Some(code) => ProcessTermination::Exited { code: code as u8 },
        None => ProcessTermination::Signaled {
            signal: status.signal().unwrap_or(0) as u8,
        },
    });
    let observation = ProcessObservation {
        termination,
        stdout: out.finish(),
        stderr: err.finish(),
    };
    observation.validate()?;
    Ok(observation)
}

#[cfg(test)]
mod tests {
    #[test]
    fn reaped_leader_irrevocably_loses_numeric_group_signal_authority() {
        use std::os::unix::process::CommandExt;
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("--list")
            .env_clear()
            .process_group(0)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let mut guard = super::ChildGuard {
            child,
            reaped: false,
        };
        assert!(guard.reap().unwrap().success());
        assert!(guard.signal(rustix::process::Signal::KILL).is_err());
    }
    // Private test-only internal barriers. The isolated helper supervisor starts
    // with env_clear; ordinary library code never consults this environment.
    pub(super) fn hook(stage: &str) {
        if std::env::var("DEMI_PROCESS_TEST_STAGE").as_deref() != Ok(stage) {
            return;
        }
        if let Ok(path) = std::env::var("DEMI_PROCESS_TEST_BARRIER") {
            std::fs::write(&path, b"ready").unwrap();
            let release = format!("{path}.release");
            while !std::path::Path::new(&release).exists() {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
        if std::env::var("DEMI_PROCESS_TEST_PANIC").as_deref() == Ok("yes") {
            panic!("process test panic");
        }
    }
}
