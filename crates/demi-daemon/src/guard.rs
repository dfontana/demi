//! A private, non-adoptable supervisor. The only permission to start Pi is a
//! GO byte sent after the durable may-start fence, over the daemon's lifeline.

use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command as StdCommand, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use nix::errno::Errno;
use nix::fcntl::{FcntlArg, OFlag, fcntl};
use nix::libc;
use nix::sys::signal::{self, SigAction, SigHandler, SigSet, SigmaskHow, Signal};
use nix::sys::stat::Mode;
use nix::unistd::{Pid, mkfifo};
use tokio::io::AsyncReadExt;
use tokio::net::unix::pipe::Receiver;
use tokio::process::{Child, Command};

use crate::writer::{self, Proof};

pub const ENTRY_ARG: &str = "--demi-headless-guard";
const GO: u8 = b'G';
const EXEC_OK: u8 = 1;
const EXEC_ERR: u8 = 2;
const STEP: Duration = Duration::from_millis(25);
const EOF_GRACE: Duration = Duration::from_millis(250);
const TERM_GRACE: Duration = Duration::from_millis(250);

pub struct GuardedProcess {
    /// The guard's process handle and Pi's ordinary stdin/stdout/stderr pipes.
    /// Do not kill the guard; drop the lifeline and wait for it to reap Pi.
    pub child: Child,
    pub lifeline: Lifeline,
    pub ready: Readiness,
}

/// Closing the daemon's only write end starts guard cleanup independently of Pi's stdin.
pub struct Lifeline {
    writer: File,
}

impl Lifeline {
    fn authorize(&mut self) -> io::Result<()> {
        send(&mut self.writer, &[GO])
    }
}

pub struct Readiness(Receiver);

impl Readiness {
    /// Successful guard exec is not readiness. Only Pi's successful exec is.
    pub async fn wait(mut self) -> io::Result<()> {
        let mut packet = [0; 5];
        self.0.read_exact(&mut packet).await.map_err(|error| {
            if error.kind() == io::ErrorKind::UnexpectedEof {
                io::Error::new(
                    error.kind(),
                    "guard closed readiness before Pi exec was confirmed",
                )
            } else {
                error
            }
        })?;
        match packet[0] {
            EXEC_OK => Ok(()),
            EXEC_ERR => {
                let errno = i32::from_ne_bytes(packet[1..].try_into().unwrap());
                let error = io::Error::from_raw_os_error(errno);
                Err(io::Error::new(error.kind(), format!("start Pi: {error}")))
            }
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid guard readiness",
            )),
        }
    }
}

/// Launch the multicall binary as the guard, not as Pi. Transfer the supplied
/// command's argv, cwd and explicit environment edits; this API provides its
/// own stdio and does not copy custom command hooks or an env_clear setting.
/// Must be called in a Tokio runtime with I/O enabled.
pub fn spawn(cmd: Command, agent_dir: &Path, generation: &str) -> io::Result<GuardedProcess> {
    let mut process = spawn_waiting(cmd, agent_dir, generation, |args| {
        let mut guard = Command::new(std::env::current_exe()?);
        guard.arg(ENTRY_ARG).args(args);
        Ok(guard)
    })?;
    // On error there is no parent-side proof post handoff. The guard may
    // already be dead. Drop our lifeline and never kill the guard here.
    process.lifeline.authorize()?;
    Ok(process)
}

fn spawn_waiting(
    cmd: Command,
    agent_dir: &Path,
    generation: &str,
    guard_command: impl FnOnce(Vec<OsString>) -> io::Result<Command>,
) -> io::Result<GuardedProcess> {
    let agent_dir = fs::canonicalize(agent_dir)?;
    let lock = writer::acquire(&agent_dir)?;
    let (life_read, life_write) = control_pipe(&agent_dir)?;
    let (ready_read, ready_write) = control_pipe(&agent_dir)?;
    let ready = Readiness(Receiver::from_file(ready_read)?);
    let fds = [
        lock.as_raw_fd(),
        life_read.as_raw_fd(),
        ready_write.as_raw_fd(),
    ];
    if fds.iter().any(|fd| *fd <= libc::STDERR_FILENO) {
        return Err(invalid_arg());
    }
    let pi = cmd.as_std();
    let mut args = vec![agent_dir.clone().into_os_string(), generation.into()];
    args.extend(fds.map(|fd| fd.to_string().into()));
    args.extend([OsString::from("--"), pi.get_program().to_owned()]);
    args.extend(pi.get_args().map(ToOwned::to_owned));
    let mut guard = guard_command(args)?;
    for (name, value) in pi.get_envs() {
        if let Some(value) = value {
            guard.env(name, value);
        } else {
            guard.env_remove(name);
        }
    }
    if let Some(cwd) = pi.get_current_dir() {
        guard.current_dir(cwd);
    }
    guard
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // SAFETY: fds live through spawn. Only in the forked child, clear
    // CLOEXEC on the three handoff fds, using async-signal-safe calls. The
    // guard restores CLOEXEC before it could spawn Pi. In the multithreaded
    // daemon none of the fds are ever inheritable by an unrelated exec.
    #[allow(unsafe_code)]
    unsafe {
        guard.pre_exec(move || {
            for fd in fds {
                if libc::fcntl(fd, libc::F_SETFD, 0) == -1 {
                    return Err(io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
    // Start the guard waiting on the lifeline before publishing may-start.
    // If demid dies after arming, a guard already exists to prove no spawn
    // on EOF. A failure to exec the guard leaves no newly armed fence.
    let child = guard.spawn()?;
    writer::arm(&lock, &agent_dir, generation)?;
    // Close the daemon's copies, without any explicit unlock. Closing the
    // unused read end before writing GO is also necessary to observe EPIPE.
    drop(lock);
    drop(life_read);
    drop(ready_write);
    Ok(GuardedProcess {
        child,
        lifeline: Lifeline { writer: life_write },
        ready,
    })
}

/// Unlike `std::io::pipe` on platforms without pipe2, opening a FIFO can set
/// CLOEXEC atomically. Otherwise concurrent daemon spawns could inherit the
/// lifeline writer and delay EOF indefinitely. No pathname survives into the
/// armed generation; the files are used as ordinary unnamed pipes from then on.
fn control_pipe(dir: &Path) -> io::Result<(File, File)> {
    static SERIAL: AtomicU64 = AtomicU64::new(0);
    let path = loop {
        let n = SERIAL.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!(".guard-pipe.{}.{n}", std::process::id()));
        match mkfifo(&path, Mode::S_IRUSR | Mode::S_IWUSR) {
            Err(Errno::EEXIST) => continue,
            result => result?,
        }
        break path;
    };
    let open = |read, write| {
        OpenOptions::new()
            .read(read)
            .write(write)
            .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&path)
    };
    let ends = (|| Ok::<_, io::Error>((open(true, false)?, open(false, true)?)))();
    let unlink = fs::remove_file(path);
    let (reader, writer) = ends?;
    unlink?;
    for end in [&reader, &writer] {
        let flags = OFlag::from_bits_truncate(fcntl(end, FcntlArg::F_GETFL)?);
        fcntl(end, FcntlArg::F_SETFL(flags - OFlag::O_NONBLOCK))?;
    }
    Ok((reader, writer))
}

// Block SIGPIPE on only this thread and consume the signal from this write, if
// generated. Neither daemon nor guard needs a process-global disposition.
fn send(pipe: &mut File, bytes: &[u8]) -> io::Result<()> {
    let mut set = SigSet::empty();
    set.add(Signal::SIGPIPE);
    let old = set.thread_swap_mask(SigmaskHow::SIG_BLOCK)?;
    let result = (|| {
        let already_pending = sigpipe_pending()?;
        let write = pipe.write_all(bytes);
        if write
            .as_ref()
            .is_err_and(|e| e.kind() == io::ErrorKind::BrokenPipe)
            && !already_pending
            && sigpipe_pending()?
        {
            set.wait()?;
        }
        write
    })();
    old.thread_set_mask()?;
    result
}

fn sigpipe_pending() -> io::Result<bool> {
    // SAFETY: sigpending initializes a valid signal set on success.
    #[allow(unsafe_code)]
    unsafe {
        let mut set = std::mem::zeroed();
        if libc::sigpending(&mut set) == -1 {
            return Err(io::Error::last_os_error());
        }
        Ok(libc::sigismember(&set, libc::SIGPIPE) == 1)
    }
}

fn invalid_arg() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        "invalid private guard invocation",
    )
}

#[allow(unsafe_code)]
unsafe fn take_fd(fd: RawFd) -> io::Result<OwnedFd> {
    // SAFETY: these are the explicitly inherited descriptors of this freshly
    // exec'd process. No Rust object owns them, and the entry rejects aliases
    // and stdio. F_SETFD also checks that the inherited descriptor is open.
    #[allow(unsafe_code)]
    unsafe {
        if libc::fcntl(fd, libc::F_GETFD) != 0 {
            return Err(invalid_arg());
        }
        if libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) == -1 {
            return Err(io::Error::last_os_error());
        }
        Ok(OwnedFd::from_raw_fd(fd))
    }
}

/// Run only as the private entry of a freshly exec'd guard, before starting
/// any runtime or threads. `args` excludes the executable and private switch.
/// Returns Pi's true exit status after cleanup, proof and lock release.
/// The binary entry may re-raise its signal to preserve the wait status.
///
/// # Safety
/// The handoff fds must be unowned descriptors inherited through exec for
/// this invocation. There must be no other code using them, or concurrently
/// spawning or reaping children in this process.
#[allow(unsafe_code)]
pub unsafe fn entry(args: impl IntoIterator<Item = OsString>) -> io::Result<ExitStatus> {
    let mut args = args.into_iter();
    let agent_dir = PathBuf::from(args.next().ok_or_else(invalid_arg)?);
    let generation = args
        .next()
        .and_then(|arg| arg.into_string().ok())
        .ok_or_else(invalid_arg)?;
    writer::validate_generation(&generation)?;
    let mut parse_fd = || {
        args.next()
            .and_then(|arg| arg.to_str()?.parse::<RawFd>().ok())
            .filter(|fd| *fd > libc::STDERR_FILENO)
            .ok_or_else(invalid_arg)
    };
    let (lock, life, ready) = (parse_fd()?, parse_fd()?, parse_fd()?);
    if lock == life
        || lock == ready
        || life == ready
        || args.next().as_deref() != Some("--".as_ref())
    {
        return Err(invalid_arg());
    }
    let program = args.next().ok_or_else(invalid_arg)?;
    // SAFETY: the entry caller guarantees sole ownership of these inherited
    // descriptors. They were checked for aliasing and stdio above.
    let (lock, mut life, mut ready) = unsafe {
        (
            File::from(take_fd(lock)?),
            File::from(take_fd(life)?),
            File::from(take_fd(ready)?),
        )
    };
    writer::validate_lock(&lock, &agent_dir)?;
    let resolve = |proof| writer::resolve(&lock, &agent_dir, &generation, proof);

    let mut go = [0];
    if let Err(error) = life.read_exact(&mut go) {
        // Demid may have died before arming us, or arm may have returned
        // an error after the durable pointer rename. Only the latter (or
        // a death after successful arm) needs an exact-generation proof.
        if writer::active_generation(&agent_dir)?.as_deref() == Some(&generation) {
            resolve(Proof::NoSpawn)?;
        }
        return Err(error);
    }
    if go != [GO] {
        resolve(Proof::NoSpawn)?;
        return Err(invalid_arg());
    }

    let start = (|| {
        if writer::active_generation(&agent_dir)?.as_deref() != Some(&generation)
            || writer::proof(&agent_dir, &generation)?.is_some()
        {
            return Err(invalid_arg());
        }
        // Ensure a zombie is retained even if an exec ancestor ignored
        // SIGCHLD. Only this private process will ever wait for Pi.
        // SAFETY: installs a default disposition, not a Rust callback.
        #[allow(unsafe_code)]
        unsafe {
            signal::sigaction(
                Signal::SIGCHLD,
                &SigAction::new(
                    SigHandler::SigDfl,
                    signal::SaFlags::empty(),
                    SigSet::empty(),
                ),
            )?;
        }
        // Open before spawning so we can close our stdio pipe ends immediately
        // afterwards without letting subsequent opens reuse 0/1/2.
        let null = File::options().read(true).write(true).open("/dev/null")?;
        let child = StdCommand::new(program)
            .args(args)
            .process_group(0)
            .spawn()?;
        Ok((child, null))
    })();
    match start {
        Ok((mut child, null)) => {
            let stdio = discard_stdio(&null);
            let mut packet = [0; 5];
            packet[0] = EXEC_OK;
            if let Err(error) = &stdio {
                packet = failure_packet(error);
            }
            // Readiness cancellation must NOT abort supervision. Only the
            // lifeline or Pi exit decides when to clean up the group.
            let _ = send(&mut ready, &packet);
            drop(ready);
            let pid = Pid::from_raw(child.id() as i32);
            if stdio.is_ok() {
                supervise(pid, &life)?;
            } else {
                stop(pid)?;
            }
            let status = child.wait()?;
            resolve(Proof::Reaped)?;
            stdio?;
            Ok(status)
        }
        Err(error) => {
            resolve(Proof::NoSpawn)?;
            let _ = send(&mut ready, &failure_packet(&error));
            Err(error)
        }
    }
}

fn discard_stdio(null: &File) -> io::Result<()> {
    for fd in [libc::STDIN_FILENO, libc::STDOUT_FILENO, libc::STDERR_FILENO] {
        loop {
            // SAFETY: null stays open; only the private guard's stdio changes.
            #[allow(unsafe_code)]
            let res = unsafe { libc::dup2(null.as_raw_fd(), fd) };
            if res >= 0 {
                break;
            }
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                return Err(error);
            }
        }
    }
    Ok(())
}

fn failure_packet(error: &io::Error) -> [u8; 5] {
    let mut packet = [0; 5];
    packet[0] = EXEC_ERR;
    packet[1..].copy_from_slice(&error.raw_os_error().unwrap_or(libc::EINVAL).to_ne_bytes());
    packet
}

fn group_signal(pid: Pid, signal: Signal) -> io::Result<()> {
    match signal::killpg(pid, signal) {
        Ok(()) | Err(Errno::ESRCH) => Ok(()),
        Err(error) => Err(error.into()),
    }
}

fn supervise(pid: Pid, life: &File) -> io::Result<()> {
    loop {
        if observe_exit(pid, false)? {
            return group_signal(pid, Signal::SIGKILL);
        }
        let mut fd = libc::pollfd {
            fd: life.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: fd is a valid single-entry poll array for this call.
        #[allow(unsafe_code)]
        let n = unsafe { libc::poll(&mut fd, 1, STEP.as_millis() as libc::c_int) };
        if n > 0 {
            // EOF (or unexpected data, or a broken lifeline).
            return stop(pid);
        }
        if n < 0 && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
            return stop(pid);
        }
    }
}

fn stop(pid: Pid) -> io::Result<()> {
    if !observe_with_grace(pid, EOF_GRACE)? {
        group_signal(pid, Signal::SIGTERM)?;
        if !observe_with_grace(pid, TERM_GRACE)? {
            group_signal(pid, Signal::SIGKILL)?;
            observe_exit(pid, true)?;
        }
    }
    // Even on natural exit during either grace period, clean up descendants
    // while the unreaped leader still pins the PID/PGID. Do not signal again
    // after wait() releases that identity.
    group_signal(pid, Signal::SIGKILL)
}

fn observe_with_grace(pid: Pid, grace: Duration) -> io::Result<bool> {
    let deadline = Instant::now() + grace;
    loop {
        if observe_exit(pid, false)? {
            return Ok(true);
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Ok(false);
        }
        std::thread::sleep(STEP.min(remaining));
    }
}

fn observe_exit(pid: Pid, block: bool) -> io::Result<bool> {
    // nix's waitid wrapper is not exposed on macOS; the POSIX libc API and
    // options are available unchanged on macOS and Linux.
    let flags = libc::WEXITED | libc::WNOWAIT | if block { 0 } else { libc::WNOHANG };
    loop {
        // SAFETY: waitid writes one siginfo_t. Starting with a zeroed buffer
        // also allows implementations to leave it unchanged on WNOHANG.
        #[allow(unsafe_code)]
        unsafe {
            let mut info: libc::siginfo_t = std::mem::zeroed();
            if libc::waitid(libc::P_PID, pid.as_raw() as libc::id_t, &mut info, flags) == 0 {
                return Ok(info.si_pid() != 0);
            }
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncBufReadExt, BufReader};
    use tokio::time::timeout;

    const TEST_DEADLINE: Duration = Duration::from_secs(5);
    const FIXTURE_COUNT: &str = "DEMI_GUARD_FIXTURE_ARGC";

    #[test]
    #[ignore = "private subprocess for guard tests"]
    fn entry_fixture() {
        // `--include-ignored` without inherited fds is harmless.
        let Ok(count) = std::env::var(FIXTURE_COUNT) else {
            return;
        };
        let args = (0..count.parse().unwrap())
            .map(|i| std::env::var_os(format!("DEMI_GUARD_FIXTURE_ARG_{i}")).unwrap());
        // SAFETY: libtest does not own these handoff fds or run other tests in
        // this invocation, and only this fixture can spawn or wait on Pi.
        #[allow(unsafe_code)]
        let status = unsafe { entry(args) };
        std::process::exit(status.ok().and_then(|s| s.code()).unwrap_or(125));
    }

    fn fixture(args: Vec<OsString>) -> io::Result<Command> {
        let mut cmd = Command::new(std::env::current_exe()?);
        cmd.args(["--ignored", "--exact", "guard::tests::entry_fixture"])
            .env(FIXTURE_COUNT, args.len().to_string());
        for (i, arg) in args.into_iter().enumerate() {
            cmd.env(format!("DEMI_GUARD_FIXTURE_ARG_{i}"), arg);
        }
        Ok(cmd)
    }

    fn start_fixture(cmd: Command, dir: &Path) -> GuardedProcess {
        let mut process = spawn_waiting(cmd, dir, "headless-1", fixture).unwrap();
        process.lifeline.authorize().unwrap();
        process
    }

    #[tokio::test]
    async fn lifeline_closes_before_go_and_proves_no_spawn() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path();
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", "touch pi-ran"]).current_dir(path);
        let GuardedProcess {
            mut child,
            lifeline,
            ready,
        } = spawn_waiting(cmd, path, "headless-1", fixture).unwrap();
        assert!(writer::held(path).unwrap());
        assert_eq!(writer::proof(path, "headless-1").unwrap(), None);
        drop(lifeline);
        assert_eq!(
            timeout(TEST_DEADLINE, ready.wait())
                .await
                .unwrap()
                .unwrap_err()
                .kind(),
            io::ErrorKind::UnexpectedEof
        );
        timeout(TEST_DEADLINE, child.wait()).await.unwrap().unwrap();
        assert!(!path.join("pi-ran").exists());
        assert_eq!(
            writer::proof(path, "headless-1").unwrap(),
            Some(Proof::NoSpawn)
        );
        assert!(writer::acquire(path).is_ok());
    }

    #[tokio::test]
    async fn guard_exec_failure_leaves_no_new_may_start_fence() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path();
        let error = spawn_waiting(Command::new("/bin/sh"), path, "headless-1", |_| {
            Ok(Command::new(path.join("missing-guard")))
        })
        .err()
        .unwrap();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        assert_eq!(writer::active_generation(path).unwrap(), None);
        assert!(writer::acquire(path).is_ok());
    }

    #[tokio::test]
    async fn pi_exec_failure_is_not_ready_and_is_proven() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path();
        let GuardedProcess {
            mut child,
            lifeline: _life,
            ready,
        } = start_fixture(Command::new(path.join("missing-pi")), path);
        let error = timeout(TEST_DEADLINE, ready.wait())
            .await
            .unwrap()
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        assert!(
            !timeout(TEST_DEADLINE, child.wait())
                .await
                .unwrap()
                .unwrap()
                .success()
        );
        assert_eq!(
            writer::proof(path, "headless-1").unwrap(),
            Some(Proof::NoSpawn)
        );
        assert!(writer::acquire(path).is_ok());
    }

    #[tokio::test]
    async fn guard_does_not_hold_pi_stdout_and_lifeline_cleans_group() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path();
        let mut cmd = Command::new("/bin/sh");
        // Both processes retain stderr, but Pi closes its stdout and ignores
        // TERM. Keep stdin open so only the lifeline can request teardown.
        cmd.args([
            "-c",
            "trap '' TERM; sleep 10 >/dev/null & exec 1>&-; echo started >&2; wait",
        ]);
        let GuardedProcess {
            mut child,
            lifeline,
            ready,
        } = start_fixture(cmd, path);
        timeout(TEST_DEADLINE, ready.wait()).await.unwrap().unwrap();
        let _stdin = child.stdin.take().unwrap();
        let mut stderr = BufReader::new(child.stderr.take().unwrap());
        let mut line = String::new();
        timeout(TEST_DEADLINE, stderr.read_line(&mut line))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(line, "started\n");
        let mut stdout = child.stdout.take().unwrap();
        timeout(TEST_DEADLINE, stdout.read_to_end(&mut Vec::new()))
            .await
            .unwrap()
            .unwrap();
        assert!(writer::held(path).unwrap());
        assert_eq!(writer::proof(path, "headless-1").unwrap(), None);
        drop(lifeline);
        timeout(TEST_DEADLINE, child.wait()).await.unwrap().unwrap();
        // A leaked descendant (or an inherited lock/lifeline) can retain a
        // pipe end. Neither stderr nor writer ownership may outlive cleanup.
        timeout(TEST_DEADLINE, stderr.read_to_end(&mut Vec::new()))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            writer::proof(path, "headless-1").unwrap(),
            Some(Proof::Reaped)
        );
        assert!(writer::acquire(path).is_ok());
    }

    #[tokio::test]
    async fn natural_exit_cleans_descendants_before_proving_reap() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path();
        let mut cmd = Command::new("/bin/sh");
        // The background process inherits stdout despite the leader exiting.
        cmd.args(["-c", "sleep 10 & exit 42"]);
        let GuardedProcess {
            mut child,
            lifeline: _life,
            ready,
        } = start_fixture(cmd, path);
        timeout(TEST_DEADLINE, ready.wait()).await.unwrap().unwrap();
        assert_eq!(
            timeout(TEST_DEADLINE, child.wait())
                .await
                .unwrap()
                .unwrap()
                .code(),
            Some(42)
        );
        let mut stdout = child.stdout.take().unwrap();
        timeout(TEST_DEADLINE, stdout.read_to_end(&mut Vec::new()))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            writer::proof(path, "headless-1").unwrap(),
            Some(Proof::Reaped)
        );
        assert!(writer::acquire(path).is_ok());
    }

    #[tokio::test]
    async fn guard_death_leaves_unresolved_fence_even_after_pi_exits() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path();
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", "IFS= read -r line"]);
        let GuardedProcess {
            mut child,
            lifeline: _life,
            ready,
        } = start_fixture(cmd, path);
        timeout(TEST_DEADLINE, ready.wait()).await.unwrap().unwrap();
        let stdin = child.stdin.take().unwrap();
        let mut stdout = child.stdout.take().unwrap();
        child.start_kill().unwrap();
        timeout(TEST_DEADLINE, child.wait()).await.unwrap().unwrap();
        drop(stdin);
        timeout(TEST_DEADLINE, stdout.read_to_end(&mut Vec::new()))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(writer::proof(path, "headless-1").unwrap(), None);
        assert!(!writer::held(path).unwrap());
        assert_eq!(
            writer::acquire(path).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
    }

    #[test]
    fn writing_to_closed_lifeline_returns_broken_pipe() {
        let dir = tempfile::tempdir().unwrap();
        let (reader, mut writer) = control_pipe(dir.path()).unwrap();
        assert!(dir.path().read_dir().unwrap().next().is_none());
        drop(reader);
        assert_eq!(
            send(&mut writer, &[GO]).unwrap_err().kind(),
            io::ErrorKind::BrokenPipe
        );
    }
}
