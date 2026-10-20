//! Ordinary Unix shell execution for trusted native worker tasks.
//!
//! Commands run as `/bin/sh -c` with the launcher's complete environment and the
//! host-assigned cwd. This is ambient OS-user authority, not a sandbox. Output is
//! captured without a size cap into mode-0600 files in a mode-0700 `/tmp` directory.
//! The model receives stdout then stderr, not a claim of cross-stream ordering; live
//! bytes are not forwarded. Each stream returns up to 512 raw bytes from each edge,
//! with `... [N bytes omitted] ...` between them when more than 1024 bytes were
//! captured. Short streams appear once and snippets use UTF-8-lossy decoding. Omitted
//! timeout means no deadline. Cancellation/timeout sends TERM, then KILL after 250 ms;
//! neither rolls back effects nor guarantees cleanup of escaped descendants.

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    os::unix::{fs::OpenOptionsExt, process::CommandExt},
    path::Path,
    process::{Child, Command, ExitStatus, Stdio},
    sync::{
        Arc,
        atomic::{AtomicU8, Ordering},
        mpsc::{self, Receiver, TryRecvError},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use anyhow::anyhow;
use async_trait::async_trait;
use demi_core::{
    Store,
    native::{MAX_OUTPUT_BYTES, NativeToolError, NativeToolResult},
    native_policy::{NativeStop, NativeTaskHost, NativeTool, NativeToolDispatch},
    provider::ProposedToolCall,
};
#[cfg(target_os = "linux")]
use demi_core::{
    native_policy::{MAX_PROPOSAL_BYTES, NativeAccess},
    provider::ToolDefinition,
};
use serde::{Deserialize, Serialize};
use tempfile::TempDir;

#[cfg(test)]
use std::path::PathBuf;

#[cfg(test)]
std::thread_local! {
    static TEST_CAPTURE_ROOT: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

const TOOL_NAME: &str = "shell";
const MAX_ARGUMENT_BYTES: usize = 4 * 1024;
// The raw UTF-8 command limit is separate from serialized argument/proposal limits:
// JSON escaping can make the effective limit lower for some command contents.
const MAX_COMMAND_BYTES: usize = 3 * 1024;
/// Per edge, per stream. A short stream (at most twice this) is returned once.
const EXCERPT_EDGE_BYTES: usize = 512;
const EXCERPT_SHORT_BYTES: usize = EXCERPT_EDGE_BYTES * 2;
const POLL_INTERVAL: Duration = Duration::from_millis(20);
const LIVE_CHECK_INTERVAL: Duration = Duration::from_millis(100);
const TERM_GRACE: Duration = Duration::from_millis(250);
const STOP_NONE: u8 = 0;
const STOP_CANCELLED: u8 = 1;
const STOP_FENCED: u8 = 2;
const STOP_STORE_UNAVAILABLE: u8 = 3;

#[cfg(all(test, target_os = "linux"))]
static FORCE_CLOSE_RANGE_FALLBACK: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Executes only in the exact directory carried by the opaque dispatch.
#[derive(Default)]
pub struct ShellHost;

impl ShellHost {
    pub fn new() -> Self {
        Self
    }

    /// Advertise shell as Work only where descriptor closure is verified.
    pub fn tools() -> Vec<NativeTool> {
        #[cfg(target_os = "linux")]
        {
            vec![NativeTool {
                definition: ToolDefinition {
                    name: TOOL_NAME.into(),
                    description: format!(
                        "Run ordinary /bin/sh command text (up to {MAX_COMMAND_BYTES} raw UTF-8 bytes) in the host-assigned cwd. Serialized arguments are limited to {MAX_ARGUMENT_BYTES} bytes and the full provider proposal, including its JSON envelope and escaping, to {MAX_PROPOSAL_BYTES} bytes; escaping can lower the effective command limit. The full launch environment is inherited. This is ambient user authority, not a sandbox. Optional timeout_seconds has no default."
                    ),
                    parameters_json: format!(
                        r#"{{"type":"object","additionalProperties":false,"properties":{{"command":{{"type":"string","maxLength":{MAX_COMMAND_BYTES}}},"timeout_seconds":{{"type":"integer","minimum":1}}}},"required":["command"]}}"#
                    ),
                },
                access: NativeAccess::Work,
            }]
        }
        #[cfg(not(target_os = "linux"))]
        {
            // Do not advertise shell until this platform has descriptor closure that
            // preserves std's pre-exec error channel. Shell launch fails closed below.
            Vec::new()
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ShellArguments {
    command: String,
    timeout_seconds: Option<u64>,
}

fn parse_arguments(call: &ProposedToolCall) -> Result<ShellArguments, NativeToolError> {
    if call.name != TOOL_NAME || call.arguments_json.len() > MAX_ARGUMENT_BYTES {
        return Err(NativeToolError::InvalidArguments);
    }
    let arguments: ShellArguments = serde_json::from_str(&call.arguments_json)
        .map_err(|_| NativeToolError::InvalidArguments)?;
    if arguments.command.len() > MAX_COMMAND_BYTES
        || arguments.command.contains('\0')
        || arguments.timeout_seconds == Some(0)
    {
        return Err(NativeToolError::InvalidArguments);
    }
    Ok(arguments)
}

#[async_trait]
impl NativeTaskHost for ShellHost {
    async fn prepare_execution(
        &self,
        requested_cwd: Option<&str>,
        inherited: &demi_core::tasks::TaskExecution,
    ) -> std::result::Result<demi_core::tasks::TaskExecution, NativeToolError> {
        crate::task_execution::prepare(requested_cwd, inherited).await
    }

    async fn execute(
        &self,
        store: &Store,
        dispatch: &NativeToolDispatch,
        stop: NativeStop,
    ) -> anyhow::Result<NativeToolResult> {
        let arguments = match parse_arguments(dispatch.call()) {
            Ok(arguments) => arguments,
            Err(error) => return Ok(NativeToolResult::Error(error)),
        };
        execute_command_at(
            store,
            dispatch,
            stop,
            dispatch.context().execution.clone(),
            arguments.command,
            arguments.timeout_seconds,
        )
        .await
    }
}

/// Shared safe Unix runner for typed harness commands. Callers must build argv
/// with `quote_argument`, never interpolate unescaped model-built shell strings.
/// Uses the same descriptor closure, process group, captures and joined workers.
pub(crate) async fn execute_command_at(
    store: &Store,
    dispatch: &NativeToolDispatch,
    stop: NativeStop,
    execution: demi_core::tasks::TaskExecution,
    command: String,
    timeout_seconds: Option<u64>,
) -> anyhow::Result<NativeToolResult> {
    if stop.is_requested() {
        return Ok(NativeToolResult::Error(NativeToolError::Cancelled));
    }
    match store.native_tool_live(dispatch).await {
        Ok(true) => {}
        Ok(false) => return Ok(NativeToolResult::Error(NativeToolError::Denied)),
        Err(_) => return Ok(NativeToolResult::Error(NativeToolError::Unavailable)),
    }

    // This join guard is deliberately not a Tokio spawn_blocking handle: dropping
    // the host future requests process cleanup and synchronously joins the worker.
    let requested_stop = Arc::new(AtomicU8::new(STOP_NONE));
    let worker_stop = Arc::clone(&requested_stop);
    let native_stop = stop.clone();
    let (sender, receiver) = mpsc::sync_channel(1);
    let join = match thread::Builder::new()
        .name("demi-shell-runner".into())
        .spawn(move || {
            let check_stop = || {
                if native_stop.is_requested() {
                    Some(StopRequest::Cancelled)
                } else {
                    stop_request(worker_stop.load(Ordering::Acquire))
                }
            };
            let result = match crate::task_execution::validate(&execution) {
                Ok(cwd) => run_shell_blocking(cwd, &command, timeout_seconds, check_stop),
                Err(_) => Err(ShellError::BeforeStart(io::Error::new(
                    io::ErrorKind::NotFound,
                    "assigned working directory unavailable",
                ))),
            };
            let _ = sender.send(result);
        }) {
        Ok(join) => join,
        Err(_) => return Ok(NativeToolResult::Error(NativeToolError::Unavailable)),
    };
    let mut worker = JoinableWorker {
        join: Some(join),
        receiver,
        requested_stop,
    };

    let mut next_live_check = Instant::now() + LIVE_CHECK_INTERVAL;
    loop {
        match worker.receiver.try_recv() {
            Ok(result) => {
                if !worker.join() {
                    return Err(anyhow!("shell worker failed"));
                }
                return match result {
                    Ok(result) => Ok(result.into_native_result()),
                    Err(ShellError::BeforeStart(error)) => {
                        Ok(NativeToolResult::Error(map_io_error(&error)))
                    }
                    Err(ShellError::UnknownOutcome) => {
                        Err(anyhow!("shell outcome could not be observed"))
                    }
                };
            }
            Err(TryRecvError::Disconnected) => {
                let joined = worker.join();
                if !joined {
                    return Err(anyhow!("shell worker failed"));
                }
                return Err(anyhow!("shell worker returned no observation"));
            }
            Err(TryRecvError::Empty) => {}
        }

        if stop.is_requested() {
            worker.request(StopRequest::Cancelled);
        }
        if Instant::now() >= next_live_check {
            next_live_check = Instant::now() + LIVE_CHECK_INTERVAL;
            match store.native_tool_live(dispatch).await {
                Ok(true) => {}
                Ok(false) => worker.request(StopRequest::Fenced),
                Err(_) => worker.request(StopRequest::StoreUnavailable),
            }
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }
}

pub(crate) fn quote_argument(argument: &str) -> String {
    format!("'{}'", argument.replace('\'', "'\\''"))
}

struct JoinableWorker {
    join: Option<JoinHandle<()>>,
    receiver: Receiver<Result<ShellResult, ShellError>>,
    requested_stop: Arc<AtomicU8>,
}

impl JoinableWorker {
    fn request(&self, request: StopRequest) {
        let value = request.code();
        let _ = self.requested_stop.compare_exchange(
            STOP_NONE,
            value,
            Ordering::AcqRel,
            Ordering::Acquire,
        );
    }

    fn join(&mut self) -> bool {
        self.join.take().is_none_or(|join| join.join().is_ok())
    }
}

impl Drop for JoinableWorker {
    fn drop(&mut self) {
        self.request(StopRequest::Cancelled);
        // Never detach a child or capture pump when the runtime aborts this future.
        let _ = self.join();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StopRequest {
    Cancelled,
    Fenced,
    StoreUnavailable,
    Timeout,
    CaptureFailure,
}

impl StopRequest {
    fn code(self) -> u8 {
        match self {
            Self::Cancelled => STOP_CANCELLED,
            Self::Fenced => STOP_FENCED,
            Self::StoreUnavailable => STOP_STORE_UNAVAILABLE,
            Self::Timeout | Self::CaptureFailure => STOP_NONE,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Cancelled => "cancelled",
            Self::Fenced => "fenced",
            Self::StoreUnavailable => "store_unavailable",
            Self::Timeout => "timeout",
            Self::CaptureFailure => "capture_failure",
        }
    }
}

fn stop_request(code: u8) -> Option<StopRequest> {
    match code {
        STOP_CANCELLED => Some(StopRequest::Cancelled),
        STOP_FENCED => Some(StopRequest::Fenced),
        STOP_STORE_UNAVAILABLE => Some(StopRequest::StoreUnavailable),
        _ => None,
    }
}

#[derive(Debug)]
enum ShellError {
    BeforeStart(io::Error),
    UnknownOutcome,
}

fn map_io_error(error: &io::Error) -> NativeToolError {
    match error.kind() {
        io::ErrorKind::PermissionDenied => NativeToolError::Permission,
        io::ErrorKind::InvalidInput | io::ErrorKind::InvalidData => {
            NativeToolError::InvalidArguments
        }
        io::ErrorKind::Interrupted => NativeToolError::Cancelled,
        io::ErrorKind::Unsupported => NativeToolError::Unavailable,
        _ => NativeToolError::Io,
    }
}

struct CaptureFiles {
    directory: TempDir,
    stdout: File,
    stderr: File,
    stdout_identity: CaptureIdentity,
    stderr_identity: CaptureIdentity,
}

#[derive(Debug)]
struct CaptureIdentity {
    // Keep the original inode alive until the final path check, preventing inode reuse
    // from making a different replacement file look like the captured artifact.
    _descriptor: File,
    device: u64,
    inode: u64,
}

impl CaptureIdentity {
    fn for_file(file: &File) -> io::Result<Self> {
        use std::os::unix::fs::MetadataExt;

        let descriptor = file.try_clone()?;
        let metadata = descriptor.metadata()?;
        Ok(Self {
            _descriptor: descriptor,
            device: metadata.dev(),
            inode: metadata.ino(),
        })
    }

    fn matches(&self, metadata: &fs::Metadata) -> bool {
        use std::os::unix::fs::MetadataExt;

        self.device == metadata.dev() && self.inode == metadata.ino()
    }
}

#[cfg(test)]
fn capture_tempdir_in(parent: &Path) -> io::Result<TempDir> {
    // TempDir creates a private 0700 directory; each capture file is explicitly
    // created with 0600 permissions.
    use std::os::unix::fs::PermissionsExt;

    tempfile::Builder::new()
        .prefix("demi-shell-")
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(parent)
}

fn create_capture_files() -> io::Result<CaptureFiles> {
    // `/tmp` is the standard shared Unix temp root. Tests may privately override it
    // with a fixture-owned directory so mutation scripts never inspect unrelated logs.
    #[cfg(test)]
    let directory = TEST_CAPTURE_ROOT
        .with(|root| root.borrow().clone())
        .map_or_else(
            || capture_tempdir_in(Path::new("/tmp")),
            |root| capture_tempdir_in(&root),
        )?;
    #[cfg(not(test))]
    let directory = {
        use std::os::unix::fs::PermissionsExt;

        tempfile::Builder::new()
            .prefix("demi-shell-")
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in("/tmp")?
    };

    let stdout = create_private_file(&directory.path().join("stdout.log"))?;
    let stderr = create_private_file(&directory.path().join("stderr.log"))?;
    let stdout_identity = CaptureIdentity::for_file(&stdout)?;
    let stderr_identity = CaptureIdentity::for_file(&stderr)?;
    Ok(CaptureFiles {
        directory,
        stdout,
        stderr,
        stdout_identity,
        stderr_identity,
    })
}

fn create_private_file(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PumpError {
    Read,
    Write,
    Sync,
    Thread,
}

impl PumpError {
    fn label(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Write => "write",
            Self::Sync => "sync",
            Self::Thread => "capture_worker",
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct PumpResult {
    bytes_seen: u64,
    error: Option<PumpError>,
}

/// Keep draining after a capture write failure so the child cannot block forever on a full pipe.
fn pump_stream(reader: impl Read, mut writer: impl Write) -> PumpResult {
    let mut reader = reader;
    let mut buffer = [0_u8; 16 * 1024];
    let mut bytes_seen = 0_u64;
    let mut failure = None;
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => {
                bytes_seen = bytes_seen.saturating_add(count as u64);
                if failure.is_none() && writer.write_all(&buffer[..count]).is_err() {
                    failure = Some(PumpError::Write);
                }
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => {
                failure.get_or_insert(PumpError::Read);
                break;
            }
        }
    }
    if failure.is_none() && writer.flush().is_err() {
        failure = Some(PumpError::Write);
    }
    PumpResult {
        bytes_seen,
        error: failure,
    }
}

fn pump_file(reader: impl Read, mut file: File) -> PumpResult {
    let mut result = pump_stream(reader, &mut file);
    if result.error.is_none() && file.sync_all().is_err() {
        result.error = Some(PumpError::Sync);
    }
    result
}

fn spawn_pump<R: Read + Send + 'static>(
    name: &'static str,
    reader: R,
    file: File,
) -> io::Result<JoinHandle<PumpResult>> {
    thread::Builder::new()
        .name(name.into())
        .spawn(move || pump_file(reader, file))
}

fn join_pump(handle: Option<JoinHandle<PumpResult>>) -> PumpResult {
    match handle {
        Some(handle) => handle.join().unwrap_or(PumpResult {
            bytes_seen: 0,
            error: Some(PumpError::Thread),
        }),
        None => PumpResult {
            bytes_seen: 0,
            error: Some(PumpError::Thread),
        },
    }
}

struct ChildGuard {
    child: Child,
    reaped: bool,
}

impl ChildGuard {
    fn pid(&self) -> libc::pid_t {
        self.child.id() as libc::pid_t
    }

    fn signal_group(&self, signal: libc::c_int) {
        if self.reaped {
            return;
        }
        // A missing process group is expected after all its members exit. Never log
        // command text, environment values, paths, or raw OS error chains.
        // SAFETY: negative pid selects the child's own process group.
        unsafe {
            libc::kill(-self.pid(), signal);
        }
    }

    /// Observe exit without reaping so the process-group ID cannot be reused before
    /// timeout/cancellation cleanup has sent its final signal.
    fn exited_unreaped(&mut self) -> io::Result<bool> {
        loop {
            // SAFETY: siginfo is zero-initialized and waitid writes it for P_PID.
            let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
            // SAFETY: this waits only for our directly spawned child and uses WNOWAIT.
            let result = unsafe {
                libc::waitid(
                    libc::P_PID,
                    self.pid() as libc::id_t,
                    &mut info,
                    libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
                )
            };
            if result == 0 {
                // SAFETY: waitid initialized siginfo on success.
                return Ok(unsafe { info.si_pid() } != 0);
            }
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            if error.raw_os_error() == Some(libc::ECHILD) {
                // A process-wide reaper violated exclusive ownership; never signal
                // this numeric process-group ID after ownership has been lost.
                self.reaped = true;
            }
            return Err(error);
        }
    }

    fn wait(&mut self) -> io::Result<ExitStatus> {
        match self.child.wait() {
            Ok(status) => {
                self.reaped = true;
                Ok(status)
            }
            Err(error) => {
                if error.raw_os_error() == Some(libc::ECHILD) {
                    // Do not signal a PID that another process-wide reaper may have reused.
                    self.reaped = true;
                }
                Err(error)
            }
        }
    }

    fn kill_and_reap(&mut self) {
        if self.reaped {
            return;
        }
        self.signal_group(libc::SIGKILL);
        let _ = self.wait();
    }
}

struct ProcessGuard {
    child: ChildGuard,
    stdout: Option<JoinHandle<PumpResult>>,
    stderr: Option<JoinHandle<PumpResult>>,
}

impl Drop for ProcessGuard {
    fn drop(&mut self) {
        // On every early return/panic, kill the tracked group and join every pump.
        self.child.kill_and_reap();
        if let Some(stdout) = self.stdout.take() {
            let _ = stdout.join();
        }
        if let Some(stderr) = self.stderr.take() {
            let _ = stderr.join();
        }
    }
}

fn ensure_child_reaper() -> io::Result<()> {
    // A process-wide SIGCHLD handler or SA_NOCLDWAIT can reap our child behind the
    // adapter, making process-group identity unsafe to signal. Fail before spawning.
    // SAFETY: sigaction writes an initialized structure and does not change disposition.
    let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
    // SAFETY: null input requests the current SIGCHLD disposition.
    if unsafe { libc::sigaction(libc::SIGCHLD, std::ptr::null(), &mut action) } != 0 {
        return Err(io::Error::last_os_error());
    }
    if action.sa_sigaction != libc::SIG_DFL || action.sa_flags & libc::SA_NOCLDWAIT != 0 {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "exclusive child wait unavailable",
        ));
    }
    Ok(())
}

unsafe fn mark_unrelated_descriptors_cloexec() -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        // Preserve std's CLOEXEC spawn-error pipe until exec, while marking every
        // unrelated descriptor CLOEXEC without relying on an RLIMIT-derived bound.
        #[cfg(test)]
        let force_fallback = FORCE_CLOSE_RANGE_FALLBACK.load(Ordering::Relaxed);
        #[cfg(not(test))]
        let force_fallback = false;
        if force_fallback {
            // Use a raw OS error rather than constructing a boxed custom error in
            // `pre_exec`, which must remain allocation- and lock-free.
            return Err(io::Error::from_raw_os_error(libc::ENOTSUP));
        }
        // SAFETY: close_range takes an inclusive fd range and no userspace pointers.
        if unsafe { libc::close_range(3, u32::MAX, libc::CLOSE_RANGE_CLOEXEC as libc::c_int) } == 0
        {
            return Ok(());
        }
        // Do not scan a guessed finite range: already-open descriptors can exceed
        // either RLIMIT_NOFILE value. A pre_exec error prevents the shell from execing.
        Err(io::Error::last_os_error())
    }
    #[cfg(target_os = "macos")]
    {
        // No verified close primitive is currently integrated with std's pre_exec
        // error pipe. In particular, do not guess from RLIMIT/sysconf or use closefrom
        // in a way that can close that pipe and hide a subsequent exec failure.
        // Keep the pre-exec path allocation-free; std reports this through its
        // spawn-error pipe and the host maps it to Unavailable.
        Err(io::Error::from_raw_os_error(libc::ENOTSUP))
    }
}

fn command(cwd: &Path, text: &str) -> io::Result<Command> {
    ensure_child_reaper()?;
    let mut command = Command::new("/bin/sh");
    command
        .arg("-c")
        .arg(text)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // `env_clear` is intentionally absent: shell and descendants inherit the full
    // process environment. pre_exec only uses async-signal-safe Unix syscalls.
    // SAFETY: the callback is final and performs only setpgid/descriptor-close syscalls.
    unsafe {
        command.pre_exec(move || {
            // SAFETY: setpgid(0, 0) makes this child the leader of a private process group.
            if libc::setpgid(0, 0) != 0 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: CLOEXEC marking keeps stdio and the spawn-error pipe intact
            // through pre_exec, then closes unrelated descriptors on exec.
            mark_unrelated_descriptors_cloexec()?;
            Ok(())
        });
    }
    Ok(command)
}

#[derive(Serialize)]
struct TerminationReport {
    requested: Option<&'static str>,
    observed: &'static str,
    exit_code: Option<i32>,
    signal: Option<i32>,
}

#[derive(Serialize)]
struct StreamReport {
    artifact: String,
    artifact_status: &'static str,
    excerpt: String,
    omitted_bytes: u64,
    bytes_seen: u64,
    capture_error: Option<&'static str>,
}

#[derive(Serialize)]
struct ShellResult {
    termination: TerminationReport,
    elapsed_ms: u64,
    capture_complete: bool,
    stdout: StreamReport,
    stderr: StreamReport,
}

impl ShellResult {
    fn into_native_result(self) -> NativeToolResult {
        match serde_json::to_string(&self) {
            Ok(output) if output.len() <= MAX_OUTPUT_BYTES => NativeToolResult::Output(output),
            Ok(_) => {
                // Keep the observed process outcome and artifact locations even if
                // an unusually large temp-root path forces removal of excerpts.
                let mut compact = self;
                compact.capture_complete = false;
                compact.stdout.excerpt.clear();
                compact.stderr.excerpt.clear();
                compact.stdout.capture_error.get_or_insert("result_limit");
                compact.stderr.capture_error.get_or_insert("result_limit");
                match serde_json::to_string(&compact) {
                    Ok(output) if output.len() <= MAX_OUTPUT_BYTES => {
                        NativeToolResult::Output(output)
                    }
                    _ => NativeToolResult::Error(NativeToolError::Limit),
                }
            }
            Err(_) => NativeToolResult::Error(NativeToolError::Unavailable),
        }
    }
}

#[derive(Debug)]
struct Excerpt {
    text: String,
    omitted_bytes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ArtifactError {
    Missing,
    Unreadable,
    Replaced,
}

fn read_excerpt(
    path: &Path,
    expected_identity: &CaptureIdentity,
) -> Result<Excerpt, ArtifactError> {
    // The command runs as the same user and can replace its artifact path. Never
    // block opening a readerless FIFO, follow a substituted symlink, or read a
    // special file; validate the opened descriptor rather than trusting the name.
    let mut options = OpenOptions::new();
    options
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
    let mut file = options.open(path).map_err(|error| {
        if error.kind() == io::ErrorKind::NotFound {
            ArtifactError::Missing
        } else {
            ArtifactError::Unreadable
        }
    })?;
    let metadata = file.metadata().map_err(|_| ArtifactError::Unreadable)?;
    if !metadata.is_file() {
        return Err(ArtifactError::Unreadable);
    }
    // The shell runs as this same user, so the artifact path is mutable. Only report
    // bytes from the inode created and pinned by the capture pump; same-inode in-place
    // edits remain possible and are not treated as an OS-user tamper boundary.
    if !expected_identity.matches(&metadata) {
        return Err(ArtifactError::Replaced);
    }
    let length = metadata.len();
    if length <= EXCERPT_SHORT_BYTES as u64 {
        let mut bytes = Vec::with_capacity(length as usize);
        file.take(length)
            .read_to_end(&mut bytes)
            .map_err(|_| ArtifactError::Unreadable)?;
        if bytes.len() as u64 != length {
            return Err(ArtifactError::Unreadable);
        }
        let excerpt = format_excerpt(length, &bytes, &[]);
        verify_capture_path(path, expected_identity)?;
        return Ok(excerpt);
    }

    let mut head = vec![0; EXCERPT_EDGE_BYTES];
    file.read_exact(&mut head)
        .map_err(|_| ArtifactError::Unreadable)?;
    file.seek(SeekFrom::Start(length - EXCERPT_EDGE_BYTES as u64))
        .map_err(|_| ArtifactError::Unreadable)?;
    let mut tail = vec![0; EXCERPT_EDGE_BYTES];
    file.read_exact(&mut tail)
        .map_err(|_| ArtifactError::Unreadable)?;
    let excerpt = format_excerpt(length, &head, &tail);
    verify_capture_path(path, expected_identity)?;
    Ok(excerpt)
}

fn verify_capture_path(
    path: &Path,
    expected_identity: &CaptureIdentity,
) -> Result<(), ArtifactError> {
    // Catch substitution while reading before returning an artifact location that no
    // longer names the captured inode. Same-user mutation can still race this check.
    let metadata = fs::symlink_metadata(path).map_err(|error| {
        if error.kind() == io::ErrorKind::NotFound {
            ArtifactError::Missing
        } else {
            ArtifactError::Unreadable
        }
    })?;
    if !metadata.file_type().is_file() {
        return Err(ArtifactError::Unreadable);
    }
    if !expected_identity.matches(&metadata) {
        return Err(ArtifactError::Replaced);
    }
    Ok(())
}

fn format_excerpt(total_bytes: u64, head: &[u8], tail: &[u8]) -> Excerpt {
    if total_bytes <= EXCERPT_SHORT_BYTES as u64 {
        return Excerpt {
            text: String::from_utf8_lossy(head).into_owned(),
            omitted_bytes: 0,
        };
    }
    let omitted_bytes = total_bytes.saturating_sub((head.len() + tail.len()) as u64);
    let head = String::from_utf8_lossy(head);
    let tail = String::from_utf8_lossy(tail);
    Excerpt {
        text: format!("{head}\n... [{omitted_bytes} bytes omitted] ...\n{tail}"),
        omitted_bytes,
    }
}

fn stream_report(
    path: &Path,
    expected_identity: &CaptureIdentity,
    pump: PumpResult,
) -> StreamReport {
    let artifact = path.to_string_lossy().into_owned();
    match read_excerpt(path, expected_identity) {
        Ok(excerpt) => StreamReport {
            artifact,
            artifact_status: "available",
            excerpt: excerpt.text,
            omitted_bytes: excerpt.omitted_bytes,
            bytes_seen: pump.bytes_seen,
            capture_error: pump.error.map(PumpError::label),
        },
        Err(error) => StreamReport {
            artifact,
            artifact_status: match error {
                ArtifactError::Missing => "missing",
                ArtifactError::Unreadable => "unreadable",
                ArtifactError::Replaced => "replaced",
            },
            excerpt: String::new(),
            omitted_bytes: 0,
            bytes_seen: pump.bytes_seen,
            capture_error: Some(match error {
                ArtifactError::Missing => "artifact_missing",
                ArtifactError::Unreadable => "artifact_unreadable",
                ArtifactError::Replaced => "artifact_replaced",
            }),
        },
    }
}

fn termination_report(status: &ExitStatus, requested: Option<StopRequest>) -> TerminationReport {
    use std::os::unix::process::ExitStatusExt;
    match status.code() {
        Some(code) => TerminationReport {
            requested: requested.map(StopRequest::label),
            observed: "exit",
            exit_code: Some(code),
            signal: None,
        },
        None => TerminationReport {
            requested: requested.map(StopRequest::label),
            observed: "signal",
            exit_code: None,
            signal: status.signal(),
        },
    }
}

fn run_shell_blocking(
    cwd: &Path,
    command_text: &str,
    timeout_seconds: Option<u64>,
    should_stop: impl Fn() -> Option<StopRequest>,
) -> Result<ShellResult, ShellError> {
    let CaptureFiles {
        directory,
        stdout: stdout_file,
        stderr: stderr_file,
        stdout_identity,
        stderr_identity,
    } = create_capture_files().map_err(ShellError::BeforeStart)?;
    let stdout_path = directory.path().join("stdout.log");
    let stderr_path = directory.path().join("stderr.log");
    let mut command = command(cwd, command_text).map_err(ShellError::BeforeStart)?;

    if let Some(request) = should_stop() {
        return Err(ShellError::BeforeStart(io::Error::new(
            io::ErrorKind::Interrupted,
            request.label(),
        )));
    }
    let started = Instant::now();
    let child = command.spawn().map_err(ShellError::BeforeStart)?;
    let mut process = ProcessGuard {
        child: ChildGuard {
            child,
            reaped: false,
        },
        stdout: None,
        stderr: None,
    };

    let stdout = process.child.child.stdout.take();
    let stderr = process.child.child.stderr.take();
    let mut requested = None;
    if let Some(reader) = stdout {
        match spawn_pump("demi-shell-stdout", reader, stdout_file) {
            Ok(handle) => process.stdout = Some(handle),
            Err(_) => requested = Some(StopRequest::CaptureFailure),
        }
    } else {
        requested = Some(StopRequest::CaptureFailure);
    }
    if let Some(reader) = stderr {
        match spawn_pump("demi-shell-stderr", reader, stderr_file) {
            Ok(handle) => process.stderr = Some(handle),
            Err(_) => requested = Some(StopRequest::CaptureFailure),
        }
    } else {
        requested = Some(StopRequest::CaptureFailure);
    }

    let mut term_sent_at = None;
    let mut kill_sent = false;
    loop {
        let exited = process
            .child
            .exited_unreaped()
            .map_err(|_| ShellError::UnknownOutcome)?;
        let stdout_done = process.stdout.as_ref().is_none_or(JoinHandle::is_finished);
        let stderr_done = process.stderr.as_ref().is_none_or(JoinHandle::is_finished);
        if requested.is_none() {
            requested = should_stop();
            if requested.is_none()
                && timeout_seconds
                    .is_some_and(|seconds| started.elapsed() >= Duration::from_secs(seconds))
            {
                requested = Some(StopRequest::Timeout);
            }
        }
        if exited && stdout_done && stderr_done && (requested.is_none() || kill_sent) {
            break;
        }

        if requested.is_some() && term_sent_at.is_none() {
            process.child.signal_group(libc::SIGTERM);
            term_sent_at = Some(Instant::now());
        }
        if !kill_sent && term_sent_at.is_some_and(|sent| sent.elapsed() >= TERM_GRACE) {
            // Keep the direct child unreaped until this last group signal, preventing
            // PID/PGID reuse. Escaped descendants remain outside this best-effort cleanup.
            process.child.signal_group(libc::SIGKILL);
            kill_sent = true;
        }
        thread::sleep(POLL_INTERVAL);
    }

    let status = process
        .child
        .wait()
        .map_err(|_| ShellError::UnknownOutcome)?;
    let stdout_pump = join_pump(process.stdout.take());
    let stderr_pump = join_pump(process.stderr.take());
    // `requested` is set for cancellation, fencing, timeout, or capture-worker
    // setup failure; otherwise the shell's actual exit/signal is reported.
    let _kept_directory = directory.keep();
    let stdout = stream_report(&stdout_path, &stdout_identity, stdout_pump);
    let stderr = stream_report(&stderr_path, &stderr_identity, stderr_pump);
    let capture_complete = stdout.capture_error.is_none() && stderr.capture_error.is_none();
    Ok(ShellResult {
        termination: termination_report(&status, requested),
        elapsed_ms: started.elapsed().as_millis().min(u64::MAX as u128) as u64,
        capture_complete,
        stdout,
        stderr,
    })
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use demi_core::{
        Command as StoreCommand, Provider, ProviderFailure, ProviderProgress, ProviderResponse,
        ProviderSelection, ProviderUsage, Runtime, RuntimeConfig, TurnOutcome, TurnResult, Work,
    };
    use serde_json::Value;
    use std::{
        fs::OpenOptions,
        os::{
            fd::{AsRawFd, FromRawFd, OwnedFd},
            unix::ffi::OsStrExt,
        },
        sync::{
            Mutex,
            atomic::{AtomicBool, AtomicUsize},
        },
    };
    use tokio::{sync::broadcast, time::timeout};

    fn run(cwd: &Path, script: &str, timeout: Option<u64>) -> ShellResult {
        run_shell_blocking(cwd, script, timeout, || None).expect("shell command observed")
    }

    struct TestCaptureRootGuard(Option<PathBuf>);

    impl TestCaptureRootGuard {
        fn set(path: &Path) -> Self {
            Self(TEST_CAPTURE_ROOT.with(|root| root.replace(Some(path.to_path_buf()))))
        }
    }

    impl Drop for TestCaptureRootGuard {
        fn drop(&mut self) {
            TEST_CAPTURE_ROOT.with(|root| *root.borrow_mut() = self.0.take());
        }
    }

    fn fixture_capture_root(test_root: &Path) -> PathBuf {
        let capture_root = test_root.join("captures");
        fs::create_dir_all(&capture_root).unwrap();
        capture_root
    }

    fn shell_quote(path: &Path) -> String {
        format!("'{}'", path.to_string_lossy().replace('\'', "'\\''"))
    }

    fn readerless_fifo(path: &Path) {
        let path = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
        // SAFETY: path is a live NUL-terminated string inside this fixture's TempDir.
        assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
    }

    fn run_artifact_substitution(replacement: &str) -> ShellResult {
        let root = tempfile::tempdir().unwrap();
        let capture_root = fixture_capture_root(root.path());
        let _capture_root = TestCaptureRootGuard::set(&capture_root);

        // This separately owned directory intentionally resembles a production
        // capture outside our override: regression bait for a global /tmp glob.
        // Our command must ignore it entirely. Neither FIFO has a writer.
        let unrelated = capture_tempdir_in(Path::new("/tmp")).unwrap();
        readerless_fifo(&unrelated.path().join("stdout.log"));
        readerless_fifo(&unrelated.path().join("stderr.log"));

        let output_pattern = format!("{}/demi-shell-*/stdout.log", shell_quote(&capture_root));
        let script = format!(
            r#"
                printf 'DMI036_STDOUT'
                printf 'DMI036_STDERR' >&2
                while :; do
                    for output in {output_pattern}; do
                        if /usr/bin/grep -Fq -- 'DMI036_STDOUT' "$output" 2>/dev/null; then
                            directory=${{output%/stdout.log}}
                            if /usr/bin/grep -Fq -- 'DMI036_STDERR' "$directory/stderr.log" 2>/dev/null; then
                                {replacement} && exit 37
                            fi
                        fi
                    done
                    /bin/sleep 0.01
                done
            "#
        );
        let started = Instant::now();
        // Run on this test thread: no helper can be killed outside ProcessGuard,
        // and the native deadline owns group termination, child reap and pump joins.
        let result = run(root.path(), &script, Some(2));
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_eq!(result.termination.requested, None);
        assert_eq!(result.termination.observed, "exit");
        assert_eq!(result.termination.exit_code, Some(37));
        assert!(!result.capture_complete);
        assert_eq!(result.stdout.bytes_seen, b"DMI036_STDOUT".len() as u64);
        assert_eq!(result.stderr.bytes_seen, b"DMI036_STDERR".len() as u64);
        // Both TempDirs remove even retained captures/FIFOs on success or unwind.
        result
    }

    fn fixture_pid(path: &Path) -> Option<libc::pid_t> {
        fs::read_to_string(path).ok()?.trim().parse().ok()
    }

    fn pidfd(pid: libc::pid_t) -> OwnedFd {
        // SAFETY: pidfd_open returns an owned handle to this fixture-recorded process;
        // no numeric PID is subsequently used to signal or reap a possibly reused PID.
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
        assert!(fd >= 0, "pidfd_open: {}", io::Error::last_os_error());
        // SAFETY: successful pidfd_open transfers the new descriptor to this OwnedFd.
        unsafe { OwnedFd::from_raw_fd(fd as i32) }
    }

    fn pidfd_exited(process: &OwnedFd) -> bool {
        let mut descriptor = libc::pollfd {
            fd: process.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: poll receives one valid, initialized descriptor and never blocks.
        assert!(unsafe { libc::poll(&mut descriptor, 1, 0) } >= 0);
        assert_eq!(descriptor.revents & (libc::POLLERR | libc::POLLNVAL), 0);
        descriptor.revents & libc::POLLIN != 0
    }

    fn remove_artifacts(result: &ShellResult) {
        if let Some(directory) = Path::new(&result.stdout.artifact).parent() {
            let _ = fs::remove_dir_all(directory);
        }
    }

    #[test]
    fn pipeline_script_and_assigned_cwd_work() {
        let cwd = tempfile::tempdir().unwrap();
        let result = run(
            cwd.path(),
            "printf 'alpha\\n' | tr '[:lower:]' '[:upper:]'; pwd -P",
            None,
        );
        assert_eq!(result.termination.observed, "exit");
        assert_eq!(result.termination.exit_code, Some(0));
        assert!(result.stdout.excerpt.starts_with("ALPHA\n"));
        assert!(
            result
                .stdout
                .excerpt
                .trim_end()
                .ends_with(cwd.path().to_str().unwrap())
        );
        remove_artifacts(&result);
    }

    #[test]
    fn omitted_timeout_has_no_implicit_deadline_and_explicit_timeout_is_seconds() {
        let cwd = tempfile::tempdir().unwrap();
        let no_deadline = run(cwd.path(), "sleep 1.2; printf complete", None);
        assert_eq!(no_deadline.termination.requested, None);
        assert_eq!(no_deadline.stdout.excerpt, "complete");
        remove_artifacts(&no_deadline);

        let timed_out = run(cwd.path(), "sleep 10", Some(1));
        assert_eq!(timed_out.termination.requested, Some("timeout"));
        assert!(timed_out.elapsed_ms >= 1_000);
        assert!(timed_out.elapsed_ms < 5_000);
        assert!(
            timed_out.termination.exit_code.is_some() || timed_out.termination.signal.is_some()
        );
        remove_artifacts(&timed_out);

        let absent: ShellArguments = serde_json::from_str(r#"{"command":"true"}"#).unwrap();
        assert_eq!(absent.timeout_seconds, None);
    }

    #[test]
    fn stdout_and_stderr_capture_are_private_and_excerpts_do_not_cap_logs() {
        use std::os::unix::fs::PermissionsExt;

        let cwd = tempfile::tempdir().unwrap();
        let result = run(
            cwd.path(),
            "printf 'out'; printf 'err' >&2; head -c 131072 /dev/zero | tr '\\000' x",
            None,
        );
        assert!(result.capture_complete);
        assert_eq!(result.stderr.excerpt, "err");
        assert_eq!(
            result.stdout.omitted_bytes,
            131075 - (EXCERPT_EDGE_BYTES * 2) as u64
        );
        assert!(result.stdout.excerpt.contains("bytes omitted"));
        assert_eq!(fs::metadata(&result.stdout.artifact).unwrap().len(), 131075);
        assert_eq!(fs::metadata(&result.stderr.artifact).unwrap().len(), 3);

        let directory = Path::new(&result.stdout.artifact).parent().unwrap();
        assert_eq!(
            fs::metadata(directory).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(&result.stdout.artifact)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        assert_eq!(
            fs::metadata(&result.stderr.artifact)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        remove_artifacts(&result);
    }

    #[test]
    fn excerpt_boundaries_invalid_utf8_and_short_output_deduplication_are_deterministic() {
        let short = format_excerpt(5, b"a\xffbcd", &[]);
        assert_eq!(short.text, "a�bcd");
        assert_eq!(short.omitted_bytes, 0);

        let head = vec![b'h'; EXCERPT_EDGE_BYTES];
        let tail = vec![b't'; EXCERPT_EDGE_BYTES];
        let long = format_excerpt(4097, &head, &tail);
        assert!(long.text.starts_with(&"h".repeat(EXCERPT_EDGE_BYTES)));
        assert!(long.text.ends_with(&"t".repeat(EXCERPT_EDGE_BYTES)));
        assert!(long.text.contains("... [3073 bytes omitted] ..."));
        assert_eq!(long.omitted_bytes, 3073);

        let cwd = tempfile::tempdir().unwrap();
        let tiny = run(cwd.path(), "printf 'short-output'", None);
        assert_eq!(tiny.stdout.excerpt.matches("short-output").count(), 1);
        assert_eq!(tiny.stdout.omitted_bytes, 0);
        remove_artifacts(&tiny);
    }

    #[test]
    fn deleted_artifact_does_not_erase_a_known_exit() {
        let cwd = tempfile::tempdir().unwrap();
        let result = run(cwd.path(), "printf 'known'", None);
        assert_eq!(result.termination.observed, "exit");
        assert_eq!(result.termination.exit_code, Some(0));
        let path = Path::new(&result.stdout.artifact);
        let identity = CaptureIdentity::for_file(&File::open(path).unwrap()).unwrap();
        fs::remove_file(path).unwrap();
        assert_eq!(
            read_excerpt(path, &identity).unwrap_err(),
            ArtifactError::Missing
        );
        assert_eq!(result.termination.exit_code, Some(0));
        remove_artifacts(&result);
    }

    #[test]
    fn replaced_fifo_artifacts_return_promptly_and_preserve_the_observed_exit() {
        let result = run_artifact_substitution(
            r#"/bin/rm -f "$output" "$directory/stderr.log" &&
                /usr/bin/mkfifo "$output" "$directory/stderr.log""#,
        );
        for stream in [&result.stdout, &result.stderr] {
            assert_eq!(stream.artifact_status, "unreadable");
            assert_eq!(stream.capture_error, Some("artifact_unreadable"));
            assert!(stream.excerpt.is_empty());
        }
    }

    #[test]
    fn replaced_regular_artifacts_are_not_reported_as_captured_and_preserve_observed_exit() {
        let result = run_artifact_substitution(
            r#"printf 'REPLACEMENT_NOT_STDOUT' > "$output.swap" &&
                /bin/mv -f "$output.swap" "$output" &&
                printf 'REPLACEMENT_NOT_STDERR' > "$directory/stderr.log.swap" &&
                /bin/mv -f "$directory/stderr.log.swap" "$directory/stderr.log""#,
        );
        for stream in [&result.stdout, &result.stderr] {
            assert_eq!(stream.artifact_status, "replaced");
            assert_eq!(stream.capture_error, Some("artifact_replaced"));
            assert!(stream.excerpt.is_empty());
        }
    }

    #[test]
    fn artifact_fixture_timeout_reaps_shell_and_leaves_no_live_blocked_grep() {
        let root = tempfile::tempdir().unwrap();
        let capture_root = fixture_capture_root(root.path());
        let _capture_root = TestCaptureRootGuard::set(&capture_root);
        readerless_fifo(&root.path().join("blocked"));
        let script = r#"
            trap 'wait "$grep_pid"; exit 42' TERM
            printf '%s\n' "$$" > shell.pid
            /usr/bin/grep -Fq -- never blocked &
            grep_pid=$!
            printf '%s\n' "$grep_pid" > grep.pid
            wait "$grep_pid"
            exit 99
        "#;
        let processes = std::cell::RefCell::new(None);
        let started = Instant::now();
        let result = run_shell_blocking(root.path(), script, Some(1), || {
            if processes.borrow().is_none()
                && let Some(shell_pid) = fixture_pid(&root.path().join("shell.pid"))
                && let Some(grep_pid) = fixture_pid(&root.path().join("grep.pid"))
                && matches!(
                    fs::read_to_string(format!("/proc/{grep_pid}/comm")).as_deref(),
                    Ok("grep\n")
                )
            {
                let shell = pidfd(shell_pid);
                let grep = pidfd(grep_pid);
                assert!(!pidfd_exited(&shell));
                assert!(!pidfd_exited(&grep));
                // SAFETY: read-only queries of our live fixture-recorded processes.
                assert_eq!(unsafe { libc::getpgid(shell_pid) }, shell_pid);
                assert_eq!(unsafe { libc::getpgid(grep_pid) }, shell_pid);
                assert_ne!(shell_pid, unsafe { libc::getpgrp() });
                *processes.borrow_mut() = Some((shell, grep));
            }
            None
        })
        .expect("native timeout observed");
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_eq!(result.termination.requested, Some("timeout"));
        assert!(result.elapsed_ms >= 1_000);
        assert_eq!(result.termination.observed, "exit");
        assert_eq!(result.termination.exit_code, Some(42));
        assert!(result.capture_complete);
        let (shell, grep) = processes
            .into_inner()
            .expect("observed the live shell and readerless-FIFO grep before timeout");
        assert!(pidfd_exited(&shell), "owned shell is no longer live");
        assert!(pidfd_exited(&grep), "owned grep is no longer live");

        // ProcessGuard must also have reaped its direct child, not just killed it.
        // P_PIDFD cannot accidentally wait for a reused numeric PID in a parallel test.
        // SAFETY: waitid receives initialized storage and our owned shell pidfd.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        assert_eq!(
            unsafe {
                libc::waitid(
                    libc::P_PIDFD,
                    shell.as_raw_fd() as libc::id_t,
                    &mut info,
                    libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
                )
            },
            -1
        );
        assert_eq!(
            io::Error::last_os_error().raw_os_error(),
            Some(libc::ECHILD)
        );
        // run_shell_blocking has joined both pumps before returning; this fixture
        // creates no helper process, observer thread, or runtime worker to detach.
    }

    #[test]
    fn unrelated_non_cloexec_descriptors_are_closed_in_child() {
        let cwd = tempfile::tempdir().unwrap();
        let file = OpenOptions::new().read(true).open("/dev/null").unwrap();
        let fd = file.as_raw_fd();
        // SAFETY: fcntl reads and updates flags for this owned descriptor.
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
        assert!(flags >= 0);
        // SAFETY: clear CLOEXEC deliberately to synthesize an unrelated inheritable fd.
        assert_eq!(
            unsafe { libc::fcntl(fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC) },
            0
        );
        let result = run(cwd.path(), &format!("test ! -e /dev/fd/{fd}"), None);
        assert_eq!(result.termination.exit_code, Some(0));
        remove_artifacts(&result);
    }

    #[test]
    fn fd_closure_fallback_never_executes_with_an_unproved_descriptor_table() {
        const HELPER: &str = "DEMI_SHELL_HIGH_FD_TEST_HELPER";
        if std::env::var_os(HELPER).as_deref() == Some(std::ffi::OsStr::new("child")) {
            use std::os::fd::FromRawFd;

            #[cfg(target_os = "linux")]
            FORCE_CLOSE_RANGE_FALLBACK.store(true, Ordering::Relaxed);

            let cwd = tempfile::tempdir().unwrap();
            let null = OpenOptions::new().read(true).open("/dev/null").unwrap();
            // SAFETY: F_DUPFD creates a new descriptor owned below by `high`.
            let fd = unsafe { libc::fcntl(null.as_raw_fd(), libc::F_DUPFD, 512) };
            assert_eq!(fd, 512, "fixture must hold the specified high descriptor");
            // SAFETY: fcntl duplicates null's descriptor; ownership transfers to File.
            let high = unsafe { File::from_raw_fd(fd) };
            // SAFETY: deliberately make the synthetic descriptor inheritable.
            let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
            assert!(flags >= 0);
            assert_eq!(
                unsafe { libc::fcntl(fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC) },
                0
            );

            // The test runs in a disposable child because RLIMIT_NOFILE is process-wide.
            // Both limits are below the already-open fd. The fallback must either
            // prove closure independently of those limits or refuse before exec.
            // SAFETY: getrlimit/setrlimit use valid resource and initialized structure.
            let mut limit: libc::rlimit = unsafe { std::mem::zeroed() };
            assert_eq!(
                unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) },
                0
            );
            assert!(limit.rlim_max >= 1024);
            limit.rlim_cur = 64;
            limit.rlim_max = 64;
            assert_eq!(unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &limit) }, 0);

            let marker = cwd.path().join("shell-executed");
            let script = format!(": > {}; test ! -e /proc/self/fd/{fd}", marker.display());
            match run_shell_blocking(cwd.path(), &script, None, || None) {
                Ok(result) => {
                    assert_eq!(
                        result.termination.exit_code,
                        Some(0),
                        "shell executed while inheritable fd {fd} remained open"
                    );
                    assert!(marker.exists());
                    remove_artifacts(&result);
                }
                Err(ShellError::BeforeStart(_)) => {
                    assert!(
                        !marker.exists(),
                        "pre-exec refusal must not launch a child with leaked fd {fd}"
                    );
                }
                Err(error) => panic!("unexpected shell observation: {error:?}"),
            }
            drop(high);
            return;
        }

        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "shell::tests::fd_closure_fallback_never_executes_with_an_unproved_descriptor_table",
                "--nocapture",
            ])
            .env_clear()
            .env(HELPER, "child")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let output = child.wait_with_output().unwrap();
                panic!(
                    "high-FD fallback helper exceeded its bound: {}",
                    String::from_utf8_lossy(&output.stderr)
                );
            }
            thread::sleep(Duration::from_millis(10));
        };
        let output = child.wait_with_output().unwrap();
        assert!(
            status.success(),
            "high-FD fallback helper failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
    }

    #[test]
    fn capture_write_failure_is_reported_while_the_pipe_is_fully_drained() {
        struct FailingWriter;
        impl Write for FailingWriter {
            fn write(&mut self, _buffer: &[u8]) -> io::Result<usize> {
                Err(io::Error::new(io::ErrorKind::WriteZero, "injected"))
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let result = pump_stream(&b"still-drain-the-entire-input"[..], FailingWriter);
        assert_eq!(
            result.bytes_seen,
            b"still-drain-the-entire-input".len() as u64
        );
        assert_eq!(result.error, Some(PumpError::Write));
    }

    #[test]
    fn dropping_the_host_worker_requests_cancel_and_joins_everything() {
        let cwd = tempfile::tempdir().unwrap();
        let requested_stop = Arc::new(AtomicU8::new(STOP_NONE));
        let worker_stop = Arc::clone(&requested_stop);
        let finished = Arc::new(AtomicBool::new(false));
        let worker_finished = Arc::clone(&finished);
        let observed = Arc::new(Mutex::new(None));
        let worker_observed = Arc::clone(&observed);
        let worker_cwd = cwd.path().to_owned();
        let marker = cwd.path().join("started-marker");
        let script = "printf started > started-marker; sleep 30";
        let (sender, receiver) = mpsc::sync_channel(1);
        let join = thread::spawn(move || {
            let result = run_shell_blocking(&worker_cwd, script, None, || {
                stop_request(worker_stop.load(Ordering::Acquire))
            });
            if let Ok(result) = &result {
                *worker_observed.lock().unwrap() =
                    Some((result.termination.requested, result.elapsed_ms));
                remove_artifacts(result);
            }
            let _ = sender.send(result);
            worker_finished.store(true, Ordering::Release);
        });
        let worker = JoinableWorker {
            join: Some(join),
            receiver,
            requested_stop,
        };

        let start_wait = Instant::now();
        while !marker.exists() && start_wait.elapsed() < Duration::from_secs(5) {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(marker.exists(), "shell fixture reached its running state");
        drop(worker);
        assert!(finished.load(Ordering::Acquire));
        let (request, elapsed) = observed.lock().unwrap().expect("observed cancellation");
        assert_eq!(request, Some("cancelled"));
        assert!(elapsed < 5_000);
    }

    #[test]
    fn child_inherits_a_synthetic_launch_environment_value_without_filtering() {
        const HELPER: &str = "DEMI_SHELL_TEST_HELPER";
        const SENTINEL: &str = "DEMI_SHELL_TEST_SENTINEL";
        if std::env::var_os(HELPER).as_deref() == Some(std::ffi::OsStr::new("child")) {
            let cwd = tempfile::tempdir().unwrap();
            let result = run(cwd.path(), &format!("printf '%s' \"${SENTINEL}\""), None);
            assert_eq!(result.stdout.excerpt, "synthetic-only-value");
            remove_artifacts(&result);
            return;
        }

        let executable = std::env::current_exe().unwrap();
        let output = Command::new(executable)
            .args([
                "--exact",
                "shell::tests::child_inherits_a_synthetic_launch_environment_value_without_filtering",
                "--nocapture",
            ])
            // This child gets only the synthetic sentinel; no user credentials are
            // inspected or copied into the deterministic helper process.
            .env_clear()
            .env(HELPER, "child")
            .env(SENTINEL, "synthetic-only-value")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
    }

    #[test]
    fn shell_tool_schema_requires_command_and_timeout_is_optional_work() {
        let tools = ShellHost::tools();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].access, NativeAccess::Work);
        assert!(
            tools[0]
                .definition
                .description
                .contains("3072 raw UTF-8 bytes")
        );
        assert!(tools[0].definition.description.contains("4096 bytes"));
        assert!(tools[0].definition.description.contains(&format!(
            "full provider proposal, including its JSON envelope and escaping, to {MAX_PROPOSAL_BYTES} bytes"
        )));
        let schema: Value = serde_json::from_str(&tools[0].definition.parameters_json).unwrap();
        assert_eq!(schema["required"], serde_json::json!(["command"]));
        assert_eq!(schema["properties"]["command"]["maxLength"], 3072);
        assert!(schema["properties"]["timeout_seconds"].is_object());
        assert!(schema["properties"]["cwd"].is_null());

        assert!(
            parse_arguments(&ProposedToolCall {
                id: "call".into(),
                name: TOOL_NAME.into(),
                arguments_json: r#"{"command":"true"}"#.into(),
            })
            .unwrap()
            .timeout_seconds
            .is_none()
        );
        assert!(
            parse_arguments(&ProposedToolCall {
                id: "call".into(),
                name: TOOL_NAME.into(),
                arguments_json: r#"{"command":"true","timeout_seconds":0}"#.into(),
            })
            .is_err()
        );
        assert!(
            parse_arguments(&ProposedToolCall {
                id: "call".into(),
                name: TOOL_NAME.into(),
                arguments_json: serde_json::json!({
                    "command": "x".repeat(MAX_COMMAND_BYTES + 1)
                })
                .to_string(),
            })
            .is_err()
        );

        // JSON escaping can exhaust the serialized-arguments budget before the
        // raw command-byte budget; the advertised effective limit is envelope-bound.
        let escaped_command = "\"".repeat(MAX_ARGUMENT_BYTES / 2 + 1);
        assert!(escaped_command.len() <= MAX_COMMAND_BYTES);
        let escaped_arguments = serde_json::json!({"command": escaped_command}).to_string();
        assert!(escaped_arguments.len() > MAX_ARGUMENT_BYTES);
        assert!(
            parse_arguments(&ProposedToolCall {
                id: "call".into(),
                name: TOOL_NAME.into(),
                arguments_json: escaped_arguments,
            })
            .is_err()
        );
    }

    #[test]
    fn unsupported_pre_exec_descriptor_closure_is_reported_as_unavailable() {
        let error = io::Error::from_raw_os_error(libc::ENOTSUP);
        assert_eq!(error.kind(), io::ErrorKind::Unsupported);
        assert_eq!(map_io_error(&error), NativeToolError::Unavailable);
    }

    #[test]
    fn realistic_validation_script_fits_actual_argument_and_proposal_envelopes() {
        let script = r#"validate_shell_script() {
  candidate="$1"
  if [ ! -f "$candidate" ]; then
    printf 'not a regular file: %s\n' "$candidate" >&2
    return 2
  fi
  if ! /bin/sh -n "$candidate"; then
    printf 'syntax error in: %s\n' "$candidate" >&2
    return 1
  fi
  if /usr/bin/grep -nE '(^|[[:space:]])(TODO|FIXME)([[:space:]]|$)' "$candidate"; then
    printf 'review unresolved markers in: %s\n' "$candidate" >&2
    return 1
  fi
  if [ -s "$candidate" ]; then
    line_count=$(/usr/bin/wc -l < "$candidate")
    printf 'checked %s lines in %s\n' "$line_count" "$candidate"
  fi
  printf 'validated %s\n' "$candidate"
}
validate_shell_script scripts/verify.sh
"#;
        assert!(script.len() > 512, "fixture must cover the former limit");
        assert!(script.len() <= MAX_COMMAND_BYTES);

        let call = ProposedToolCall {
            id: "validation-call".into(),
            name: TOOL_NAME.into(),
            arguments_json: serde_json::json!({
                "command": script,
                "timeout_seconds": 30,
            })
            .to_string(),
        };
        assert!(call.arguments_json.len() <= MAX_ARGUMENT_BYTES);
        assert!(parse_arguments(&call).is_ok());

        let response = ProviderResponse {
            text: "run the ordinary shell validation function".into(),
            response_id: None,
            usage: ProviderUsage {
                input_tokens: None,
                output_tokens: None,
                total_tokens: None,
            },
            tool_calls: vec![call],
        };
        let proposal = serde_json::to_vec(&response).unwrap();
        assert!(proposal.len() <= MAX_PROPOSAL_BYTES);
    }

    struct ShellProposalProvider {
        calls: AtomicUsize,
    }

    #[async_trait]
    impl Provider for ShellProposalProvider {
        async fn turn(&self, _work: Work) -> anyhow::Result<TurnOutcome> {
            Ok(TurnOutcome::Reply("unused typed fallback".into()))
        }

        fn selection(&self) -> Option<ProviderSelection> {
            Some(ProviderSelection {
                provider: "shell-fixture".into(),
                model: "deterministic".into(),
            })
        }

        fn ledger_metadata(&self) -> (&str, &str, &str) {
            ("shell-fixture", "1", "deterministic-test")
        }

        async fn turn_typed(
            &self,
            _work: Work,
            _progress: broadcast::Sender<ProviderProgress>,
        ) -> Result<TurnResult, ProviderFailure> {
            if self.calls.fetch_add(1, Ordering::AcqRel) == 0 {
                Ok(TurnResult {
                    outcome: TurnOutcome::Reply("run fixture shell command".into()),
                    response: Some(ProviderResponse {
                        text: "run fixture shell command".into(),
                        response_id: None,
                        usage: ProviderUsage {
                            input_tokens: None,
                            output_tokens: None,
                            total_tokens: None,
                        },
                        tool_calls: vec![ProposedToolCall {
                            id: "shell-call-1".into(),
                            name: TOOL_NAME.into(),
                            arguments_json: r#"{"command":"printf runtime-bound"}"#.into(),
                        }],
                    }),
                })
            } else {
                Ok(TurnResult {
                    outcome: TurnOutcome::Reply("done".into()),
                    response: None,
                })
            }
        }
    }

    #[tokio::test]
    async fn runtime_persists_shell_result_with_native_run_provenance() {
        let store = Store::memory().await.unwrap();
        let root = store
            .execute(
                "root",
                StoreCommand::CreateRoot {
                    name: "root".into(),
                },
            )
            .await
            .unwrap()
            .agent_id;
        store
            .execute(
                "input",
                StoreCommand::Send {
                    target_id: root.clone(),
                    source_id: None,
                    text: "run a synthetic fixture command".into(),
                },
            )
            .await
            .unwrap();
        let cwd = tempfile::tempdir().unwrap();
        let host = Arc::new(ShellHost::new());
        let policy = store
            .native_policy(
                &root,
                ShellHost::tools(),
                crate::native_tools::OrdinaryNativeHost::execution(cwd.path())
                    .await
                    .unwrap(),
            )
            .await
            .unwrap();
        policy.set_direct_work(true);
        let runtime = Runtime::start_with_native_policy(
            store.clone(),
            Arc::new(ShellProposalProvider {
                calls: AtomicUsize::new(0),
            }),
            RuntimeConfig {
                max_workers: 1,
                poll_interval: Duration::from_millis(5),
            },
            policy.clone(),
            host,
        )
        .await
        .unwrap();
        policy.activate();

        let invocation = timeout(Duration::from_secs(5), async {
            loop {
                let entries = store.invocations(&root, 0, 32).await.unwrap();
                if let Some(entry) = entries
                    .into_iter()
                    .find(|entry| entry.intent.target == TOOL_NAME)
                    && entry.state == demi_core::InvocationState::Succeeded
                {
                    break entry;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("shell invocation completed");
        runtime.shutdown().await.unwrap();

        assert_eq!(invocation.intent.agent_id, root);
        assert_eq!(invocation.intent.version, "ordinary-native-v1");
        let observation = store
            .native_tool_observation(&invocation.intent.id)
            .await
            .unwrap()
            .expect("bounded shell observation persisted");
        assert!(observation.contains("runtime-bound"));
        assert!(observation.contains("native_task"));
        let result: Value = serde_json::from_str(&observation).unwrap();
        let artifact = result["data"]["stdout"]["artifact"].as_str().unwrap();
        let artifact_dir = Path::new(artifact).parent().unwrap();
        let _ = fs::remove_dir_all(artifact_dir);
        let snapshot = store.snapshot(&root).await.unwrap();
        assert!(snapshot.messages.iter().any(
            |message| message.role == "tool_result" && message.content.contains("shell-call-1")
        ));
    }
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn macos_shell_remains_unadvertised_and_fails_closed() {
    assert!(ShellHost::tools().is_empty());
    let cwd = tempfile::tempdir().unwrap();
    let marker = cwd.path().join("shell-ran");
    let command = format!("printf must-not-run > '{}'", marker.display());
    match run_shell_blocking(cwd.path(), &command, None, || None) {
        Err(ShellError::BeforeStart(error)) => {
            assert_eq!(error.kind(), io::ErrorKind::Unsupported);
        }
        Err(ShellError::UnknownOutcome) => panic!("macOS shell failed after execution started"),
        Ok(_) => panic!("macOS shell must fail closed before execution"),
    }
    assert!(!marker.exists());
}
