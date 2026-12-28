//! A blocking JSON-RPC client for `demid.sock`, with daemon auto-start.

use std::collections::VecDeque;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::Shutdown;
use std::os::fd::AsFd;
use std::os::unix::fs::{FileTypeExt, OpenOptionsExt};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use demi_daemon::paths::Paths;
use demi_daemon::util::{Result, ctx};
use demi_protocol::PROTOCOL_VERSION;
use demi_protocol::daemon::{
    ClientKind, DaemonInfo, Empty, Hello, NoEffect, Notification, NotificationSettings, RpcError,
    TUI_ALERTS_CAPABILITY, TuiAlert, TuiAlertsSubscribeParams, method,
};
use demi_protocol::env;
use demi_protocol::ids::AgentId;
use nix::errno::Errno;
use nix::fcntl::{Flock, FlockArg};
use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use serde::Deserialize;
use serde_json::{Value, json};

mod api;

pub(crate) const START_WAIT: Duration = Duration::from_secs(10);
const START_LOCK_WAIT: Duration = Duration::from_secs(10);
pub(crate) const START_POLL: Duration = Duration::from_millis(20);
const CHILD_CLEANUP_WAIT: Duration = Duration::from_secs(1);
const CALL_TIMEOUT: Duration = Duration::from_secs(30);
const PROBE_TIMEOUT_MS: u16 = 500;
/// Overrides the ordinary call deadline in milliseconds (tests, diagnosis).
const CALL_TIMEOUT_ENV: &str = "DEMI_RPC_TIMEOUT_MS";
/// Methods whose reply may legitimately outlast [`CALL_TIMEOUT`] because the
/// daemon waits on an agent or the harness before answering. The request is
/// still sent under the ordinary deadline; only the wait for the reply is
/// longer. Add a method here when it is expected to block.
const LONG_REPLIES: &[(&str, Duration)] = &[
    // attach.begin waits for the worker to settle by design. The daemon
    // commits the lease intent before waiting, and a repeated attach.begin
    // returns that lease or reports the handoff in progress, so an expired
    // wait leaves the intent in place and never starts a second writer.
    (method::ATTACH_BEGIN, Duration::from_secs(24 * 60 * 60)),
    // Pi compaction is a model call over the whole session; a long session
    // can take minutes.
    (method::AGENTS_COMPACT, Duration::from_secs(10 * 60)),
];
const TIMEOUT_PREFIX: &str = "demid RPC timeout";

/// A typed call's outcome; the CLI and TUI stringify the error at their edge.
pub(crate) type CallResult<T> = std::result::Result<T, CallError>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CallError {
    code: Option<i64>,
    no_effect: Option<NoEffect>,
    message: String,
}

impl CallError {
    /// Local and transport errors conservatively lack no-effect proof.
    pub(crate) fn message(message: impl Into<String>) -> Self {
        Self {
            code: None,
            no_effect: None,
            message: message.into(),
        }
    }

    pub(crate) fn not_attempted(message: impl Into<String>) -> Self {
        Self {
            no_effect: Some(NoEffect::NotAttempted),
            ..Self::message(message)
        }
    }

    #[cfg(test)]
    pub(crate) fn rpc(code: i64, message: impl Into<String>) -> Self {
        Self::from(RpcError::new(code, message))
    }

    pub(crate) fn no_effect(&self) -> Option<NoEffect> {
        self.no_effect
    }

    pub(crate) fn code(&self) -> Option<i64> {
        self.code
    }
}

impl From<RpcError> for CallError {
    fn from(error: RpcError) -> Self {
        Self {
            code: Some(error.code),
            no_effect: error.no_effect(),
            message: error.message,
        }
    }
}

impl std::fmt::Display for CallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl From<String> for CallError {
    fn from(message: String) -> Self {
        Self::message(message)
    }
}

impl From<&str> for CallError {
    fn from(message: &str) -> Self {
        Self::message(message)
    }
}

/// The CLI edge: typed calls fail with [`CallError`], commands with text.
impl From<CallError> for String {
    fn from(error: CallError) -> Self {
        error.message
    }
}

#[derive(Clone, Copy)]
struct RpcTimeouts {
    call: Duration,
    long_replies: &'static [(&'static str, Duration)],
}

impl RpcTimeouts {
    /// The reply deadline for `method`: its [`LONG_REPLIES`] entry, never
    /// shorter than the ordinary deadline.
    fn reply(&self, method: &str) -> Duration {
        self.long_replies
            .iter()
            .find(|(name, _)| *name == method)
            .map_or(self.call, |(_, timeout)| (*timeout).max(self.call))
    }
}

impl Default for RpcTimeouts {
    fn default() -> Self {
        Self {
            call: std::env::var(CALL_TIMEOUT_ENV)
                .ok()
                .and_then(|ms| ms.parse().ok())
                .filter(|ms| *ms > 0)
                .map_or(CALL_TIMEOUT, Duration::from_millis),
            long_replies: LONG_REPLIES,
        }
    }
}

struct DeadlineReader {
    socket: UnixStream,
    deadline: Option<Instant>,
}

impl Read for DeadlineReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        // A peer can send the final frame and close before this refill. Some
        // Unix sockets then reject SO_RCVTIMEO even though bytes remain readable.
        // Poll instead, leaving reads without a deadline (the event feed) blocking.
        if let Some(deadline) = self.deadline {
            let mut fds = [PollFd::new(self.socket.as_fd(), PollFlags::POLLIN)];
            loop {
                let millis = remaining(deadline)?.as_nanos().div_ceil(1_000_000);
                let timeout = PollTimeout::try_from(millis).unwrap_or(PollTimeout::MAX);
                if poll(&mut fds, timeout)? != 0 {
                    break;
                }
            }
            // No other reader can consume the readiness; hangup/error must also
            // reach read(), which returns any queued bytes before EOF.
        }
        self.socket.read(buf)
    }
}

pub(crate) struct Client {
    reader: BufReader<DeadlineReader>,
    next: u64,
    timeouts: RpcTimeouts,
    poisoned: bool,
    /// Notifications read while awaiting a reply (subscribers only).
    notes: VecDeque<Value>,
    notification_settings: NotificationSettings,
    capabilities: Vec<String>,
}

pub(super) fn inherited_agent_id(paths: &Paths) -> Option<AgentId> {
    if std::env::var_os(env::SOCKET).as_deref() != Some(paths.socket().as_os_str()) {
        return None;
    }
    std::env::var(env::AGENT_ID)
        .ok()
        .filter(|id| !id.trim().is_empty())
        .map(AgentId)
}

pub(super) enum DaemonProbe {
    NoSocket,
    Unreachable,
    Incompatible,
    Reachable,
}

impl Client {
    /// Anonymous CLI hello only: no autostart, agent identity, presence or status inventory.
    pub(super) fn probe(paths: &Paths) -> DaemonProbe {
        let socket = paths.socket();
        match fs::metadata(&socket) {
            Ok(meta) if meta.file_type().is_socket() => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => return DaemonProbe::NoSocket,
            _ => return DaemonProbe::Unreachable,
        }
        connect_probe(&socket)
            .and_then(probe_hello)
            .unwrap_or(DaemonProbe::Unreachable)
    }

    fn open(paths: &Paths) -> std::io::Result<Client> {
        Ok(Self::from_stream(
            UnixStream::connect(paths.socket())?,
            RpcTimeouts::default(),
        ))
    }

    fn from_stream(stream: UnixStream, timeouts: RpcTimeouts) -> Self {
        Self {
            reader: BufReader::new(DeadlineReader {
                socket: stream,
                deadline: None,
            }),
            next: 0,
            timeouts,
            poisoned: false,
            notes: VecDeque::new(),
            notification_settings: NotificationSettings::default(),
            capabilities: Vec::new(),
        }
    }

    /// Connects to a running daemon without starting one or saying hello.
    pub(crate) fn raw(paths: &Paths) -> Result<Client> {
        Self::open(paths).map_err(|_| "demid is not running".to_owned())
    }

    /// No autostart. Only an absent listener means "not running"; a live
    /// daemon refusing hello (including version skew) is a real error.
    pub(crate) fn connect_existing(paths: &Paths) -> Result<Option<Client>> {
        let mut c = match Self::open(paths) {
            Ok(c) => c,
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
                ) =>
            {
                return Ok(None);
            }
            Err(e) => return Err(format!("connect to demid: {e}")),
        };
        c.hello(paths)?;
        Ok(Some(c))
    }

    /// Connects and says hello, starting the daemon first if none is
    /// running. Concurrent clients serialize on `start.lock`, so at most
    /// one starts a daemon; the daemon itself holds `demid.lock`.
    pub(crate) fn connect(paths: &Paths) -> Result<Client> {
        Self::connect_as(paths, ClientKind::Cli)
    }

    /// A distinct hello kind protects against an older daemon's registration
    /// side effect. In particular, do not probe an old daemon with `tui`.
    pub(crate) fn connect_tui(paths: &Paths) -> Result<Client> {
        Self::connect_as(paths, ClientKind::TerminalTui)
    }

    pub(crate) fn subscribe_alerts(
        paths: &Paths,
        install_disconnect: impl FnOnce(Box<dyn FnOnce() + Send>) -> bool,
    ) -> Result<Self> {
        // Optional delivery must not start a dead daemon, or keep a stale
        // subscriber alive when a terminal handoff races this connection.
        let stream = connect_probe(&paths.socket()).map_err(ctx("connect desktop alert feed"))?;
        let mut client = Self::from_stream(stream, RpcTimeouts::default());
        let disconnect = client
            .disconnect_handle()
            .ok_or("cannot clone desktop alert socket")?;
        if !install_disconnect(disconnect) {
            return Err("desktop alert feed canceled".into());
        }
        client.hello_as(ClientKind::TerminalTui, inherited_agent_id(paths))?;
        if !client.has_capability(TUI_ALERTS_CAPABILITY) || !client.notification_settings().desktop
        {
            return Err("daemon does not offer desktop alerts on this path".into());
        }
        let _: Empty = client.request(
            method::TUI_ALERTS_SUBSCRIBE,
            &TuiAlertsSubscribeParams::Unfocused {},
            "decode alert subscription",
        )?;
        Ok(client)
    }

    /// A dedicated socket receives only small alert frames after its receipt.
    pub(crate) fn next_alert(&mut self) -> Option<TuiAlert> {
        self.reader.get_mut().deadline = None;
        let line = read_lf_frame(&mut self.reader.by_ref().take(2048)).ok()??;
        match serde_json::from_str(&line).ok()? {
            Notification::TuiAlert(alert) => Some(alert),
            _ => None,
        }
    }

    /// A transfer belongs to the live daemon that offered its generation.
    /// Losing that daemon never starts a replacement from a copy worker.
    pub(crate) fn connect_tui_existing(paths: &Paths) -> Result<Client> {
        let mut client = Self::raw(paths)?;
        client.hello_as(ClientKind::TerminalTui, inherited_agent_id(paths))?;
        Ok(client)
    }

    fn connect_as(paths: &Paths, kind: ClientKind) -> Result<Client> {
        Self::connect_with_caller(paths, kind, inherited_agent_id(paths))
    }

    /// An explicit identity for an artifact command. The daemon authorizes
    /// scope from this hello, never from a creator supplied in RPC params.
    pub(crate) fn connect_cli_as(paths: &Paths, caller: Option<AgentId>) -> Result<Client> {
        Self::connect_with_caller(paths, ClientKind::Cli, caller)
    }

    fn connect_with_caller(
        paths: &Paths,
        kind: ClientKind,
        caller: Option<AgentId>,
    ) -> Result<Client> {
        let mut c = match Self::open(paths) {
            Ok(c) => c,
            Err(_) => start(paths)?,
        };
        c.hello_as(kind, caller)?;
        Ok(c)
    }

    pub(crate) fn notification_settings(&self) -> NotificationSettings {
        self.notification_settings
    }

    pub(crate) fn has_capability(&self, capability: &str) -> bool {
        self.capabilities.iter().any(|item| item == capability)
    }

    pub(crate) fn attachment_generation(&self) -> Option<&str> {
        use demi_protocol::attachment::{CAPABILITY, GENERATION_PREFIX};
        if !self.has_capability(CAPABILITY) {
            return None;
        }
        self.capabilities
            .iter()
            .find_map(|s| s.strip_prefix(GENERATION_PREFIX))
    }

    fn hello(&mut self, paths: &Paths) -> Result<()> {
        self.hello_as(ClientKind::Cli, inherited_agent_id(paths))
    }

    fn hello_as(&mut self, kind: ClientKind, agent_id: Option<AgentId>) -> Result<()> {
        let hello = Hello {
            panel_launch: None,
            bridge_coordination: false,
            client: kind,
            protocol_version: PROTOCOL_VERSION,
            desktop_environment: None,
            agent_id,
        };
        let info: DaemonInfo = self
            .request(method::HELLO, &hello, "decode hello")
            .map_err(|error| {
                if error.code() == Some(RpcError::VERSION) {
                    // An older daemon may suggest a restart that is unsafe
                    // across a storage boundary. Don't relay its instructions.
                    format!(
                        "running daemon is incompatible with client protocol {PROTOCOL_VERSION}; \
                             use a matching client. See docs/guide.md before switching versions."
                    )
                } else if kind == ClientKind::TerminalTui && error.code() == Some(RpcError::INVALID_PARAMS) {
                    "running daemon does not recognize the terminal TUI; use a matching client and daemon. See docs/guide.md before switching versions.".into()
                } else {
                    error.to_string()
                }
            })?;
        self.notification_settings = info.notification_settings;
        self.capabilities = info.capabilities;
        Ok(())
    }

    pub(crate) fn call(
        &mut self,
        method: &str,
        params: Value,
    ) -> std::result::Result<Value, CallError> {
        let (send, reply) = (self.timeouts.call, self.timeouts.reply(method));
        self.call_with_timeout(method, params, send, reply)
    }

    fn call_with_timeout(
        &mut self,
        method: &str,
        params: Value,
        send_timeout: Duration,
        reply_timeout: Duration,
    ) -> std::result::Result<Value, CallError> {
        if self.poisoned {
            return Err(CallError::not_attempted(
                "demid connection is unusable after a transport failure",
            ));
        }
        self.next = self
            .next
            .checked_add(1)
            .ok_or_else(|| CallError::not_attempted("demid RPC request id exhausted"))?;
        let id = self.next;
        // Start the deadline before serialization too, so a large request
        // cannot silently make the nominal transport bound meaningless.
        let started = Instant::now();
        let deadline = started + send_timeout;
        let req = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        let mut bytes = serde_json::to_vec(&req)
            .map_err(|error| CallError::not_attempted(format!("encode request: {error}")))?;
        bytes.push(b'\n');
        if let Err(error) = write_until(&mut self.reader.get_mut().socket, &bytes, deadline) {
            return Err(self
                .transport_error("sending", method, send_timeout, error)
                .into());
        }
        let deadline = started + reply_timeout;

        loop {
            let line = match self.read_line_until(Some(deadline)) {
                Ok(Some(line)) => line,
                Ok(None) => {
                    self.close();
                    return Err("demid closed the connection".into());
                }
                Err(error) => {
                    return Err(self
                        .transport_error("awaiting", method, reply_timeout, error)
                        .into());
                }
            };
            let v: Value = match serde_json::from_str(&line) {
                Ok(v) => v,
                Err(error) => {
                    self.close();
                    return Err(CallError::message(format!("bad reply: {error}")));
                }
            };
            if v.get("id").is_none() {
                self.notes.push_back(v);
                continue;
            }
            if v["id"] != id {
                continue;
            }
            if let Some(e) = v.get("error") {
                let e: RpcError = serde_json::from_value(e.clone()).map_err(ctx("bad error"))?;
                return Err(e.into());
            }
            // A missing field is not a successful null receipt (for example,
            // project.dismissHandoff). Preserve the unknown outcome.
            return v
                .get("result")
                .cloned()
                .ok_or_else(|| CallError::message("bad reply: missing result"));
        }
    }

    /// The next notification after `events.subscribe`, waiting as long as it
    /// takes. An error means the connection is gone.
    pub(crate) fn notification(&mut self) -> Result<Value> {
        if let Some(v) = self.notes.pop_front() {
            return Ok(v);
        }
        if self.poisoned {
            return Err("demid connection is unusable after a transport failure".into());
        }
        loop {
            let line = match self.read_line_until(None) {
                Ok(Some(line)) => line,
                Ok(None) => {
                    self.close();
                    return Err("demid closed the connection".into());
                }
                Err(error) => {
                    self.close();
                    return Err(format!("reading notifications: {error}"));
                }
            };
            let v: Value = serde_json::from_str(&line).map_err(|error| {
                self.close();
                format!("bad notification: {error}")
            })?;
            if v.get("id").is_none() {
                return Ok(v);
            }
        }
    }

    fn read_line_until(&mut self, deadline: Option<Instant>) -> io::Result<Option<String>> {
        // As before, only socket refills enforce the wait deadline. A whole
        // buffered frame can be returned without a socket read.
        self.reader.get_mut().deadline = deadline;
        read_lf_frame(&mut self.reader)
    }

    fn transport_error(
        &mut self,
        action: &str,
        method: &str,
        timeout: Duration,
        error: io::Error,
    ) -> String {
        self.close();
        if is_timeout(&error) {
            format!(
                "{TIMEOUT_PREFIX} while {action} {method} after {}; outcome may be unknown; connection closed and request not retried",
                format_duration(timeout)
            )
        } else {
            format!("{action}: {error}")
        }
    }

    pub(crate) fn input_reporter(&self) -> Option<demi_tui::InputReporter> {
        let mut writer = FeedInputWriter(self.reader.get_ref().socket.try_clone().ok()?);
        Some(Box::new(move |tick| writer.report(tick)))
    }

    pub(crate) fn disconnect_handle(&self) -> Option<Box<dyn FnOnce() + Send>> {
        let socket = self.reader.get_ref().socket.try_clone().ok()?;
        Some(Box::new(move || {
            let _ = socket.shutdown(std::net::Shutdown::Both);
        }))
    }

    pub(crate) fn close(&mut self) {
        self.poisoned = true;
        let _ = self.reader.get_ref().socket.shutdown(Shutdown::Both);
    }
}

fn read_lf_frame(reader: &mut impl BufRead) -> io::Result<Option<String>> {
    let mut line = Vec::new();
    reader.read_until(b'\n', &mut line)?;
    match line.pop() {
        None => Ok(None),
        Some(b'\n') => String::from_utf8(line)
            .map(Some)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error)),
        // An unterminated frame is partial EOF even if its bytes aren't UTF-8.
        Some(_) => Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "demid closed during a partial reply",
        )),
    }
}

/// Bound connects for doctor and optional feeds before RPC timeouts apply.
fn connect_probe(path: &std::path::Path) -> io::Result<UnixStream> {
    use std::os::fd::AsRawFd;

    use nix::fcntl::{FcntlArg, FdFlag, OFlag, fcntl};
    use nix::sys::socket::{AddressFamily, SockFlag, SockType, UnixAddr, connect, socket};

    let addr = UnixAddr::new(path)?;
    let fd = socket(
        AddressFamily::Unix,
        SockType::Stream,
        SockFlag::empty(),
        None,
    )?;
    fcntl(&fd, FcntlArg::F_SETFD(FdFlag::FD_CLOEXEC))?;
    fcntl(&fd, FcntlArg::F_SETFL(OFlag::O_NONBLOCK))?;
    let connected = connect(fd.as_raw_fd(), &addr);
    let stream = UnixStream::from(fd);
    match connected {
        Ok(()) => {}
        Err(Errno::EINPROGRESS) => {
            let mut fds = [PollFd::new(stream.as_fd(), PollFlags::POLLOUT)];
            if poll(&mut fds, PROBE_TIMEOUT_MS)? == 0 {
                return Err(io::ErrorKind::TimedOut.into());
            }
            if let Some(error) = stream.take_error()? {
                return Err(error);
            }
        }
        Err(error) => return Err(error.into()),
    }
    stream.set_nonblocking(false)?;
    Ok(stream)
}

// This one-shot connection expects only a small hello reply, not an event
// stream. Bound the whole exchange (including trickled bytes) and its memory.
fn probe_hello(mut stream: UnixStream) -> io::Result<DaemonProbe> {
    let deadline = Instant::now() + Duration::from_millis(u64::from(PROBE_TIMEOUT_MS));
    let hello = Hello {
        panel_launch: None,
        bridge_coordination: false,
        client: ClientKind::Cli,
        protocol_version: PROTOCOL_VERSION,
        desktop_environment: None,
        agent_id: None,
    };
    let id = 1;
    let request = json!({"jsonrpc": "2.0", "id": id, "method": method::HELLO, "params": hello});
    write_until(&mut stream, format!("{request}\n").as_bytes(), deadline)?;

    let reader = DeadlineReader {
        socket: stream,
        deadline: Some(deadline),
    };
    // Limit the socket reads, not just the bytes consumed from the buffer.
    let Some(line) = read_lf_frame(&mut BufReader::new(reader.take(8192)))? else {
        return Ok(DaemonProbe::Unreachable);
    };
    Ok(probe_reply(serde_json::from_str(&line)?, id))
}

fn probe_reply(reply: Value, id: u64) -> DaemonProbe {
    if reply["jsonrpc"] != "2.0" || reply["id"] != id {
        return DaemonProbe::Unreachable;
    }
    match (reply.get("result"), reply.get("error")) {
        (Some(info), None) => match DaemonInfo::deserialize(info) {
            Ok(info) if info.protocol_version == PROTOCOL_VERSION => DaemonProbe::Reachable,
            Ok(_) => DaemonProbe::Incompatible,
            Err(_) => DaemonProbe::Unreachable,
        },
        (None, Some(error))
            if matches!(
                RpcError::deserialize(error).ok().map(|e| e.code),
                Some(RpcError::VERSION | RpcError::METHOD_NOT_FOUND)
            ) =>
        {
            DaemonProbe::Incompatible
        }
        _ => DaemonProbe::Unreachable,
    }
}

/// After subscribing, the reader never sends requests. This single writer
/// can report/clear input even when the separate command host is busy.
struct FeedInputWriter(UnixStream);

impl FeedInputWriter {
    fn report(&mut self, tick: Option<u64>) -> Result<()> {
        use demi_protocol::daemon::{TuiPresence, TuiSettledInput, method};
        let params = TuiPresence::Input {
            settled_input: TuiSettledInput {
                last_input_monotonic_ms: tick,
            },
        };
        let mut bytes = serde_json::to_vec(&json!({
            "jsonrpc": "2.0", "method": method::TUI_PRESENCE, "params": params,
        }))
        .map_err(ctx("encode TUI input presence"))?;
        bytes.push(b'\n');
        // Best effort and bounded: never wait for an RPC reply in the UI.
        // On failure the caller drops the writer, revoking the feed (and
        // discarding any partial frame) via shutdown.
        write_until(
            &mut self.0,
            &bytes,
            Instant::now() + Duration::from_millis(10),
        )
        .map_err(ctx("write TUI input presence"))
    }
}

impl Drop for FeedInputWriter {
    fn drop(&mut self) {
        let _ = self.0.shutdown(Shutdown::Both);
    }
}

fn write_until(stream: &mut UnixStream, mut bytes: &[u8], deadline: Instant) -> io::Result<()> {
    while !bytes.is_empty() {
        stream.set_write_timeout(Some(remaining(deadline)?))?;
        match stream.write(bytes) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(count) => bytes = &bytes[count..],
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn remaining(deadline: Instant) -> io::Result<Duration> {
    let duration = deadline.saturating_duration_since(Instant::now());
    if duration.is_zero() {
        Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "RPC deadline elapsed",
        ))
    } else {
        Ok(duration)
    }
}

fn is_timeout(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
    )
}

fn format_duration(duration: Duration) -> String {
    if duration.as_secs() >= 1 {
        format!("{}s", duration.as_secs())
    } else {
        format!("{}ms", duration.as_millis())
    }
}

enum StartLock {
    Connected(Client),
    Acquired(Flock<File>),
}

fn start(paths: &Paths) -> Result<Client> {
    demi_daemon::paths::private_dir(&paths.runtime)?;
    let f = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(paths.start_lock())
        .map_err(ctx("start.lock"))?;
    let _lock = match acquire_start_lock(paths, f, START_LOCK_WAIT)? {
        StartLock::Connected(client) => return Ok(client),
        StartLock::Acquired(lock) => lock,
    };

    // Another client may have started it while we waited for the lock.
    if let Ok(c) = Client::open(paths) {
        return Ok(c);
    }
    fs::create_dir_all(&paths.state).map_err(ctx("state dir"))?;
    let log_path = paths.daemon_log();
    let log = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(&log_path)
        .map_err(ctx("demid.log"))?;
    // A startup failure reports only what this daemon wrote, not the
    // errors of earlier failed starts above it in the same log.
    let log_start = log.metadata().map_or(0, |m| m.len());
    let exe = std::env::current_exe().map_err(ctx("current exe"))?;
    let mut cmd = Command::new(exe);
    cmd.arg("daemon")
        .stdin(Stdio::null())
        .stdout(log.try_clone().map_err(ctx("demid.log"))?)
        .stderr(log);
    detach_daemon(&mut cmd);
    let mut child = cmd.spawn().map_err(ctx("start demid"))?;
    wait_for_daemon(paths, &mut child, &log_path, log_start, START_WAIT)
}

fn acquire_start_lock(paths: &Paths, mut file: File, timeout: Duration) -> Result<StartLock> {
    let deadline = Instant::now() + timeout;
    loop {
        // If the lock owner has already started the daemon, don't make this
        // caller wait for the owner's eventual lock release.
        if let Ok(client) = Client::open(paths) {
            return Ok(StartLock::Connected(client));
        }

        match Flock::lock(file, FlockArg::LockExclusiveNonblock) {
            Ok(lock) => return Ok(StartLock::Acquired(lock)),
            Err((returned_file, error)) => {
                file = returned_file;
                if error != Errno::EWOULDBLOCK {
                    return Err(format!("start.lock: {error}"));
                }
                let delay = deadline.saturating_duration_since(Instant::now());
                if delay.is_zero() {
                    return Err(format!(
                        "timed out waiting for start.lock after {}",
                        format_duration(timeout)
                    ));
                }
                thread::sleep(delay.min(START_POLL));
            }
        }
    }
}

#[allow(unsafe_code)]
fn detach_daemon(cmd: &mut Command) {
    // SAFETY: setsid is async-signal-safe. The child exits if it fails,
    // rather than briefly running demid in the client's terminal session.
    unsafe {
        cmd.pre_exec(|| nix::unistd::setsid().map(|_| ()).map_err(Into::into));
    }
}

fn wait_for_daemon(
    paths: &Paths,
    child: &mut Child,
    log_path: &std::path::Path,
    log_start: u64,
    timeout: Duration,
) -> Result<Client> {
    let deadline = Instant::now() + timeout;
    let mut child_status = None;
    loop {
        if let Ok(client) = Client::open(paths) {
            return Ok(client);
        }

        if child_status.is_none() {
            child_status = match child.try_wait() {
                Ok(status) => status,
                Err(error) => {
                    stop_child(child);
                    return Err(ctx("wait for demid")(error));
                }
            };
        }
        // A separately launched daemon can hold demid.lock briefly before
        // binding its socket. Let that daemon finish instead of reporting the
        // startup child's expected "already running" exit as a failure.
        if let Some(status) = child_status
            && daemon_lock(paths) != DaemonLock::Held
        {
            if let Ok(client) = Client::open(paths) {
                return Ok(client);
            }
            return Err(startup_exit_error(status, log_path, log_start));
        }

        if Instant::now() >= deadline {
            break;
        }
        thread::sleep(START_POLL.min(deadline.saturating_duration_since(Instant::now())));
    }

    // The final probe closes the race with a daemon that bound its socket at
    // the deadline. Never kill a process that is reachable as demid.
    if let Ok(client) = Client::open(paths) {
        return Ok(client);
    }
    if child_status.is_none() {
        stop_child(child);
    }
    Err(format!(
        "demid did not start within {}; see {}",
        format_duration(timeout),
        log_path.display()
    ))
}

/// One probe, with the existing caller-specific error policies preserved:
/// startup waits only for proven contention; shutdown also waits when flock
/// failed unexpectedly, so it never claims that such a daemon has stopped.
/// An unopenable lock file has always counted as unheld in both callers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DaemonLock {
    Unheld,
    Held,
    Unknown,
}

pub(crate) fn daemon_lock(paths: &Paths) -> DaemonLock {
    let Ok(file) = OpenOptions::new().write(true).open(paths.lock()) else {
        return DaemonLock::Unheld;
    };
    match Flock::lock(file, FlockArg::LockExclusiveNonblock) {
        Ok(_) => DaemonLock::Unheld,
        Err((_, error)) => lock_error(error),
    }
}

fn lock_error(error: Errno) -> DaemonLock {
    if error == Errno::EWOULDBLOCK {
        DaemonLock::Held
    } else {
        DaemonLock::Unknown
    }
}

fn stop_child(child: &mut Child) {
    if child.try_wait().ok().flatten().is_some() {
        return;
    }
    let _ = child.kill();
    let deadline = Instant::now() + CHILD_CLEANUP_WAIT;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return,
            Ok(None) | Err(_) if Instant::now() < deadline => {
                thread::sleep(START_POLL.min(deadline.saturating_duration_since(Instant::now())));
            }
            Ok(None) | Err(_) => return,
        }
    }
}

fn startup_exit_error(
    status: std::process::ExitStatus,
    log_path: &std::path::Path,
    log_start: u64,
) -> String {
    let log = fs::read(log_path).unwrap_or_default();
    let start = usize::try_from(log_start)
        .unwrap_or(usize::MAX)
        .min(log.len());
    let tail = String::from_utf8_lossy(&log[start..]);
    let tail: Vec<&str> = tail.lines().rev().take(5).collect();
    format!(
        "demid exited ({status}): {}",
        tail.into_iter().rev().collect::<Vec<_>>().join("\n")
    )
}

#[cfg(test)]
pub(crate) fn socket_test_dir() -> tempfile::TempDir {
    // Scoped TMPDIR paths can be longer than sockaddr_un permits.
    tempfile::Builder::new()
        .prefix("demi-client-")
        .tempdir_in("/tmp")
        .unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::net::UnixListener;
    use std::path::PathBuf;
    use std::sync::mpsc;

    use tempfile::TempDir;

    const TEST_TIMEOUT: Duration = Duration::from_millis(100);
    const SLOW_ATTACH: &[(&str, Duration)] = &[("attach.begin", Duration::from_secs(60))];
    const QUICK_ATTACH: &[(&str, Duration)] = &[("attach.begin", TEST_TIMEOUT)];

    fn paths(tmp: &TempDir) -> Paths {
        Paths {
            runtime: tmp.path().join("runtime"),
            state: tmp.path().join("state"),
            data: tmp.path().join("data"),
            cache: tmp.path().join("cache"),
        }
    }

    fn deadlines() -> RpcTimeouts {
        RpcTimeouts {
            call: TEST_TIMEOUT,
            long_replies: SLOW_ATTACH,
        }
    }

    #[test]
    fn doctor_probe_requires_lf_within_its_byte_budget() {
        let hello = json!({"jsonrpc": "2.0", "id": 1, "result": {
            "daemonVersion": "test", "protocolVersion": PROTOCOL_VERSION
        }})
        .to_string();
        for (frame_len, has_lf, reachable) in [
            (8192, true, true),
            (8193, true, false),
            (hello.len(), false, false),
        ] {
            let mut frame = hello.as_bytes().to_vec();
            frame.resize(frame_len - usize::from(has_lf), b' ');
            if has_lf {
                frame.push(b'\n');
            }
            let (socket, mut peer) = UnixStream::pair().unwrap();
            let fake = thread::spawn(move || {
                read_request(&mut peer).unwrap();
                let written = peer.write_all(&frame);
                if frame_len <= 8192 {
                    written.unwrap();
                }
            });
            let result = probe_hello(socket).unwrap_or(DaemonProbe::Unreachable);
            assert!(
                matches!(
                    (result, reachable),
                    (DaemonProbe::Reachable, true) | (DaemonProbe::Unreachable, false)
                ),
                "{frame_len} bytes, LF: {has_lf}"
            );
            fake.join().unwrap();
        }
    }

    #[test]
    fn daemon_lock_probe_distinguishes_contention_from_unknown_errors() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = paths(&tmp);
        assert_eq!(daemon_lock(&paths), DaemonLock::Unheld);
        fs::create_dir_all(&paths.runtime).unwrap();
        let file = File::create(paths.lock()).unwrap();
        assert_eq!(daemon_lock(&paths), DaemonLock::Unheld);
        let lock = Flock::lock(file, FlockArg::LockExclusiveNonblock).unwrap();
        assert_eq!(daemon_lock(&paths), DaemonLock::Held);
        drop(lock);
        assert_eq!(daemon_lock(&paths), DaemonLock::Unheld);
        assert_eq!(lock_error(Errno::EWOULDBLOCK), DaemonLock::Held);
        assert_eq!(lock_error(Errno::EIO), DaemonLock::Unknown);
        fs::remove_file(paths.lock()).unwrap();
        fs::create_dir(paths.lock()).unwrap();
        assert_eq!(
            daemon_lock(&paths),
            DaemonLock::Unheld,
            "open errors retain existing policy"
        );
    }

    #[test]
    fn connect_existing_does_not_start_a_missing_daemon() {
        let tmp = socket_test_dir();
        let paths = paths(&tmp);
        assert!(Client::connect_existing(&paths).unwrap().is_none());
        assert!(!paths.runtime.exists(), "must not create startup files");
    }

    #[test]
    fn connect_existing_says_cli_hello() {
        let tmp = socket_test_dir();
        let paths = paths(&tmp);
        fs::create_dir_all(&paths.runtime).unwrap();
        let listener = UnixListener::bind(paths.socket()).unwrap();
        let daemon = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let request: Value =
                serde_json::from_slice(&read_request(&mut stream).unwrap()).unwrap();
            assert_eq!(request["method"], "hello");
            assert_eq!(request["params"]["client"], "cli");
            assert_eq!(request["params"]["protocolVersion"], PROTOCOL_VERSION);
            let response = json!({
                "jsonrpc": "2.0", "id": request["id"],
                "result": {"daemonVersion": "test", "protocolVersion": PROTOCOL_VERSION,
                    "notificationSettings": {"desktop": false, "bell": false}}
            });
            writeln!(stream, "{response}").unwrap();
        });
        let client = Client::connect_existing(&paths).unwrap().unwrap();
        assert_eq!(
            client.notification_settings(),
            NotificationSettings {
                desktop: false,
                bell: false
            }
        );
        daemon.join().unwrap();
    }

    #[test]
    fn desktop_alerts_do_not_subscribe_on_legacy_or_disabled_daemons() {
        let tmp = socket_test_dir();
        let paths = paths(&tmp);
        fs::create_dir_all(&paths.runtime).unwrap();
        let listener = UnixListener::bind(paths.socket()).unwrap();
        for (capability, enabled) in [("tui.alerts.v1", true), (TUI_ALERTS_CAPABILITY, false)] {
            let daemon = thread::spawn({
                let listener = listener.try_clone().unwrap();
                move || {
                    let (mut stream, _) = listener.accept().unwrap();
                    stream
                        .set_read_timeout(Some(Duration::from_secs(5)))
                        .unwrap();
                    let request: Value =
                        serde_json::from_slice(&read_request(&mut stream).unwrap()).unwrap();
                    assert_eq!(request["method"], "hello");
                    assert_eq!(request["params"]["client"], "terminal_tui");
                    let response = json!({
                        "jsonrpc": "2.0", "id": request["id"],
                        "result": {"daemonVersion": "test", "protocolVersion": PROTOCOL_VERSION,
                            "capabilities": [capability], "notificationSettings": {"desktop": enabled}}
                    });
                    writeln!(stream, "{response}").unwrap();
                    assert!(read_request(&mut stream).is_none(), "must not subscribe");
                }
            });
            assert!(Client::subscribe_alerts(&paths, |_| true).is_err());
            daemon.join().unwrap();
        }
    }

    #[test]
    fn terminal_imports_require_the_conversation_fenced_protocol_and_cache_epoch() {
        use demi_protocol::attachment::{CAPABILITY, GENERATION_PREFIX};

        let (socket, _peer) = UnixStream::pair().unwrap();
        let mut client = Client::from_stream(socket, deadlines());
        client.capabilities = vec!["attachments.v1".into(), format!("{GENERATION_PREFIX}old")];
        assert_eq!(client.attachment_generation(), None);
        client.capabilities = vec![CAPABILITY.into()];
        assert_eq!(client.attachment_generation(), None);
        client.capabilities.push(format!("{GENERATION_PREFIX}new"));
        assert_eq!(client.attachment_generation(), Some("new"));
    }

    #[test]
    fn dedicated_alert_reader_accepts_only_small_complete_alert_frames() {
        let alert = TuiAlert {
            title: "Test".into(),
            body: "Pending".into(),
            offered_monotonic_ms: 10,
        };
        let frame = serde_json::to_string(&Notification::TuiAlert(alert.clone())).unwrap();
        for (line, expected) in [
            (format!("{frame}\n"), Some(alert)),
            (format!("{frame}{}\n", " ".repeat(2048)), None),
            (frame, None),
            ("{\"method\":\"lagged\"}\n".into(), None),
        ] {
            let (socket, mut peer) = UnixStream::pair().unwrap();
            peer.write_all(line.as_bytes()).unwrap();
            drop(peer);
            let mut client = Client::from_stream(socket, deadlines());
            assert_eq!(client.next_alert(), expected);
        }
    }

    #[test]
    fn new_tui_is_refused_before_legacy_registration_without_fallback() {
        #[derive(serde::Deserialize)]
        #[serde(rename_all = "snake_case")]
        enum LegacyKind {
            Tui,
            Cli,
            Bridge,
            Mcp,
        }
        let tmp = socket_test_dir();
        let paths = paths(&tmp);
        fs::create_dir_all(&paths.runtime).unwrap();
        let listener = UnixListener::bind(paths.socket()).unwrap();
        let daemon = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let request: Value =
                serde_json::from_slice(&read_request(&mut stream).unwrap()).unwrap();
            assert_eq!(request["method"], "hello");
            assert_eq!(request["params"]["protocolVersion"], PROTOCOL_VERSION);
            assert!(request["params"].get("desktopEnvironment").is_none());
            assert!(
                serde_json::from_value::<LegacyKind>(request["params"]["client"].clone()).is_err(),
                "the old daemon must reject hello before capturing desktop context"
            );
            let response = json!({
                "jsonrpc": "2.0", "id": request["id"],
                "error": {"code": RpcError::INVALID_PARAMS, "message": "unknown legacy client kind"}
            });
            writeln!(stream, "{response}").unwrap();
            let mut byte = [0];
            assert_eq!(
                stream.read(&mut byte).unwrap(),
                0,
                "client closes before any follow-up"
            );
            listener
        });
        let error = Client::connect_tui(&paths)
            .err()
            .expect("incompatible daemon must be refused");
        assert!(
            error.contains("does not recognize the terminal TUI"),
            "{error}"
        );
        let listener = daemon.join().unwrap();
        listener.set_nonblocking(true).unwrap();
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
    }

    #[test]
    fn hello_uses_the_version_error_code_instead_of_message_text() {
        let tmp = socket_test_dir();
        let paths = paths(&tmp);
        fs::create_dir_all(&paths.runtime).unwrap();
        let listener = UnixListener::bind(paths.socket()).unwrap();
        let daemon = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let request: Value =
                serde_json::from_slice(&read_request(&mut stream).unwrap()).unwrap();
            let response = json!({
                "jsonrpc": "2.0", "id": request["id"],
                "error": {"code": RpcError::VERSION, "message": "version mismatch"}
            });
            writeln!(stream, "{response}").unwrap();
        });
        let error = match Client::connect_existing(&paths) {
            Ok(_) => panic!("version mismatch was accepted"),
            Err(error) => error,
        };
        assert!(error.contains("running daemon is incompatible"));
        assert!(error.contains("docs/guide.md"));
        daemon.join().unwrap();
    }

    #[test]
    fn no_hello_reply_times_out_and_closes_the_partial_connection() {
        let tmp = socket_test_dir();
        let paths = paths(&tmp);
        fs::create_dir_all(&paths.runtime).unwrap();
        let listener = UnixListener::bind(paths.socket()).unwrap();
        let (request_seen_tx, request_seen_rx) = mpsc::channel();
        let daemon = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut byte = [0];
            while byte[0] != b'\n' {
                stream.read_exact(&mut byte).unwrap();
                request.push(byte[0]);
            }
            request_seen_tx.send(request).unwrap();
            // Simulate a daemon that accepted hello but never replied. It
            // tries a late response only after the timed-out caller closed.
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            assert_eq!(stream.read(&mut byte).unwrap(), 0);
            let _ = stream.write_all(br#"{"jsonrpc":"2.0","id":1,"result":{}}"#);
            let _ = stream.write_all(b"\n");
        });

        let mut client =
            Client::from_stream(UnixStream::connect(paths.socket()).unwrap(), deadlines());
        let began = Instant::now();
        let error = client.hello(&paths).unwrap_err();
        let elapsed = began.elapsed();
        assert!(error.starts_with(TIMEOUT_PREFIX), "{error}");
        assert!(error.contains("awaiting hello"), "{error}");
        assert!(error.contains("outcome may be unknown"), "{error}");
        assert!(elapsed < Duration::from_secs(2), "{elapsed:?}");
        assert!(client.poisoned);
        assert!(
            client
                .call("daemon.status", json!({}))
                .unwrap_err()
                .to_string()
                .contains("unusable")
        );
        let request = request_seen_rx.recv().unwrap();
        assert!(
            String::from_utf8(request)
                .unwrap()
                .contains("\"method\":\"hello\"")
        );
        daemon.join().unwrap();
    }

    #[test]
    fn attach_begin_uses_its_long_wait_policy() {
        let (client_stream, mut daemon_stream) = UnixStream::pair().unwrap();
        let daemon = thread::spawn(move || {
            let mut byte = [0];
            while byte[0] != b'\n' {
                daemon_stream.read_exact(&mut byte).unwrap();
            }
            thread::sleep(Duration::from_millis(150));
            daemon_stream
                .write_all(br#"{"jsonrpc":"2.0","id":1,"result":{"leaseId":"lease"}}"#)
                .unwrap();
            daemon_stream.write_all(b"\n").unwrap();
        });
        let mut client = Client::from_stream(client_stream, deadlines());
        let began = Instant::now();
        let result = client.attach_begin(&AgentId::from("agent"), false).unwrap();
        assert_eq!(result["leaseId"], "lease");
        assert!(began.elapsed() > TEST_TIMEOUT);
        daemon.join().unwrap();
    }

    #[test]
    fn a_slow_compaction_outlasts_the_ordinary_deadline() {
        let (client_stream, mut daemon_stream) = UnixStream::pair().unwrap();
        let daemon = thread::spawn(move || {
            read_request(&mut daemon_stream).unwrap();
            thread::sleep(TEST_TIMEOUT * 3);
            daemon_stream
                .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"tokensBefore\":9}}\n")
                .unwrap();
        });
        let timeouts = RpcTimeouts {
            call: TEST_TIMEOUT,
            long_replies: LONG_REPLIES,
        };
        assert_eq!(timeouts.reply("agents.list"), TEST_TIMEOUT);
        let mut client = Client::from_stream(client_stream, timeouts);
        let result = client.compact(AgentId::from("agent"), None, None).unwrap();
        assert_eq!(result.tokens_before, Some(9));
        assert!(!client.poisoned);
        daemon.join().unwrap();
    }

    #[test]
    fn large_transcript_reply_fits_ordinary_deadline() {
        use demi_protocol::acp::{ContentBlock, SessionUpdate};

        let message = "Résultat\n".repeat(26_214);
        let entries = (0..32)
            .map(|index| {
                json!({"at": index, "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "messageId": format!("m{index}"),
                    "content": {"type": "text", "text": message}
                }})
            })
            .collect::<Vec<_>>();
        let mut reply = serde_json::to_vec(&json!({"jsonrpc": "2.0", "id": 1, "result": {
            "entries": entries, "before": null, "unavailableLaunches": []
        }}))
        .unwrap();
        reply.push(b'\n');
        let (client_stream, mut peer) = UnixStream::pair().unwrap();
        let fake = thread::spawn(move || {
            let request: Value = serde_json::from_slice(&read_request(&mut peer).unwrap()).unwrap();
            assert_eq!(request["method"], method::TRANSCRIPT_GET);
            peer.write_all(&reply)
        });
        let mut client = Client::from_stream(
            client_stream,
            RpcTimeouts {
                call: Duration::from_secs(5),
                long_replies: LONG_REPLIES,
            },
        );
        let page = client
            .transcript(AgentId::from("agent"), None, None)
            .unwrap();
        fake.join().unwrap().unwrap();
        assert_eq!(page.transcript.entries.len(), 32);
        for entry in page.transcript.entries {
            let SessionUpdate::AgentMessageChunk(chunk) = entry.update else {
                panic!("expected an assistant message");
            };
            let ContentBlock::Text(text) = chunk.content else {
                panic!("expected message text");
            };
            assert_eq!(text.text, message);
        }
    }

    #[test]
    fn one_read_can_supply_a_reply_and_subsequent_notifications() {
        let (client_stream, mut peer) = UnixStream::pair().unwrap();
        let fake = thread::spawn(move || {
            read_request(&mut peer).unwrap();
            // Exercise notes queued before the reply and frames buffered behind it.
            peer.write_all(b"{\"method\":\"first\"}\n{\"id\":1,\"result\":true}\n{\"id\":9}\n{\"method\":\"second\"}\r\n")
                .unwrap();
            // Once subscribed, idle time must not inherit the RPC deadline.
            thread::sleep(TEST_TIMEOUT * 3);
            peer.write_all(b"{\"method\":\"third\"}\n").unwrap();
        });
        let mut client = Client::from_stream(client_stream, deadlines());
        assert_eq!(
            client.call(method::EVENTS_SUBSCRIBE, json!({})).unwrap(),
            true
        );
        for expected in ["first", "second", "third"] {
            assert_eq!(client.notification().unwrap()["method"], expected);
        }
        fake.join().unwrap();
    }

    #[test]
    fn deadline_reader_drains_a_closed_peer_before_eof() {
        let (socket, mut peer) = UnixStream::pair().unwrap();
        peer.write_all(b"last frame\n").unwrap();
        drop(peer);
        let mut client = Client::from_stream(socket, deadlines());
        let deadline = Some(Instant::now() + Duration::from_secs(2));
        assert_eq!(
            client.read_line_until(deadline).unwrap(),
            Some("last frame".to_owned())
        );
        assert_eq!(client.read_line_until(deadline).unwrap(), None);
    }

    #[test]
    fn eof_and_invalid_utf8_are_distinguished_by_lf() {
        for (bytes, expected) in [
            (b"".as_slice(), None),
            (b"\xff".as_slice(), Some(io::ErrorKind::UnexpectedEof)),
            (b"\xff\n".as_slice(), Some(io::ErrorKind::InvalidData)),
        ] {
            let (client_stream, mut peer) = UnixStream::pair().unwrap();
            peer.write_all(bytes).unwrap();
            peer.shutdown(Shutdown::Write).unwrap();
            let mut client = Client::from_stream(client_stream, deadlines());
            let outcome = client.read_line_until(None);
            match expected {
                None => assert!(outcome.unwrap().is_none()),
                Some(kind) => assert_eq!(outcome.unwrap_err().kind(), kind),
            }
        }
    }

    #[test]
    fn trickled_reply_still_expires_without_replay() {
        let (client_stream, mut peer) = UnixStream::pair().unwrap();
        let fake = thread::spawn(move || {
            peer.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            read_request(&mut peer).unwrap();
            for byte in b"{\"id\":1,\"result\":true}\n" {
                if peer.write_all(&[*byte]).is_err() {
                    break;
                }
                thread::sleep(TEST_TIMEOUT / 4);
            }
            // The request was sent exactly once, then the client closed.
            assert!(read_request(&mut peer).is_none());
        });
        let mut client = Client::from_stream(client_stream, deadlines());
        let error = client
            .call(method::TRANSCRIPT_GET, json!({}))
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("RPC timeout while awaiting transcript.get"),
            "{error}"
        );
        assert!(error.contains("not retried"), "{error}");
        assert!(client.poisoned);
        fake.join().unwrap();
    }

    fn read_request(stream: &mut UnixStream) -> Option<Vec<u8>> {
        let mut request = Vec::new();
        let mut byte = [0];
        loop {
            match stream.read(&mut byte) {
                Ok(0) => return None,
                Ok(_) if byte[0] == b'\n' => return Some(request),
                Ok(_) => request.push(byte[0]),
                Err(error) => panic!("{error}"),
            }
        }
    }

    #[test]
    fn daemon_rpc_error_is_not_a_timeout_and_keeps_the_connection() {
        let (client_stream, mut daemon_stream) = UnixStream::pair().unwrap();
        let daemon = thread::spawn(move || {
            read_request(&mut daemon_stream).unwrap();
            daemon_stream
                .write_all(
                    b"{\"jsonrpc\":\"2.0\",\"id\":1,\"error\":{\"code\":-32000,\"message\":\"agent is stopping\"}}\n",
                )
                .unwrap();
            read_request(&mut daemon_stream).unwrap();
            daemon_stream
                .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"ok\":true}}\n")
                .unwrap();
        });
        let mut client = Client::from_stream(client_stream, deadlines());
        let error = client.call("agents.stop", json!({})).unwrap_err();
        assert_eq!(error.code(), Some(-32000));
        assert_eq!(error.to_string(), "agent is stopping");
        assert!(!error.to_string().starts_with(TIMEOUT_PREFIX));
        assert!(!client.poisoned);
        assert_eq!(client.call("agents.list", json!({})).unwrap()["ok"], true);
        daemon.join().unwrap();
    }

    #[test]
    fn attach_begin_timeout_sends_once_and_closes_without_retry() {
        let (client_stream, mut daemon_stream) = UnixStream::pair().unwrap();
        let daemon = thread::spawn(move || {
            daemon_stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut requests = 0;
            while read_request(&mut daemon_stream).is_some() {
                requests += 1;
            }
            requests
        });
        let mut client = Client::from_stream(
            client_stream,
            RpcTimeouts {
                call: TEST_TIMEOUT,
                long_replies: QUICK_ATTACH,
            },
        );
        let began = Instant::now();
        let error = client
            .attach_begin(&AgentId::from("agent"), false)
            .unwrap_err()
            .to_string();
        assert!(error.starts_with(TIMEOUT_PREFIX), "{error}");
        assert!(error.contains("awaiting attach.begin"), "{error}");
        assert!(error.contains("not retried"), "{error}");
        assert!(began.elapsed() < Duration::from_secs(2));
        assert!(client.poisoned);
        // The daemon sees exactly one attach.begin, then EOF from the close.
        assert_eq!(daemon.join().unwrap(), 1);
    }

    #[test]
    fn stalled_large_write_times_out_and_does_not_retry() {
        let (client_stream, _peer) = UnixStream::pair().unwrap();
        let mut client = Client::from_stream(client_stream, deadlines());
        let payload = "x".repeat(8 * 1024 * 1024);
        let began = Instant::now();
        let error = client
            .call("large", json!({"payload": payload}))
            .unwrap_err();
        let elapsed = began.elapsed();
        assert!(error.to_string().contains("RPC timeout"), "{error}");
        assert!(error.to_string().contains("sending large"), "{error}");
        assert!(error.to_string().starts_with(TIMEOUT_PREFIX), "{error}");
        assert!(elapsed < Duration::from_secs(2), "{elapsed:?}");
        assert!(client.poisoned);
        assert!(
            client
                .call("large", json!({}))
                .unwrap_err()
                .to_string()
                .contains("unusable")
        );
    }

    #[test]
    fn held_start_lock_times_out_with_temporary_paths() {
        let tmp = socket_test_dir();
        let paths = paths(&tmp);
        fs::create_dir_all(&paths.runtime).unwrap();
        let lock_path = paths.runtime.join("start.lock");
        let holder_file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(lock_path)
            .unwrap();
        let _holder = Flock::lock(holder_file, FlockArg::LockExclusiveNonblock).unwrap();
        let contender = OpenOptions::new()
            .write(true)
            .open(paths.runtime.join("start.lock"))
            .unwrap();

        let began = Instant::now();
        let error = match acquire_start_lock(&paths, contender, TEST_TIMEOUT) {
            Ok(_) => panic!("start lock unexpectedly acquired"),
            Err(error) => error,
        };
        let elapsed = began.elapsed();
        assert!(
            error.contains("timed out waiting for start.lock"),
            "{error}"
        );
        assert!(elapsed >= TEST_TIMEOUT, "{elapsed:?}");
        assert!(elapsed < Duration::from_secs(2), "{elapsed:?}");
    }

    #[test]
    fn held_start_lock_still_connects_to_a_running_daemon() {
        let tmp = socket_test_dir();
        let paths = paths(&tmp);
        fs::create_dir_all(&paths.runtime).unwrap();
        let listener = UnixListener::bind(paths.socket()).unwrap();
        let lock_path = paths.runtime.join("start.lock");
        let holder_file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)
            .unwrap();
        let _holder = Flock::lock(holder_file, FlockArg::LockExclusiveNonblock).unwrap();
        let contender = OpenOptions::new().write(true).open(&lock_path).unwrap();

        let began = Instant::now();
        let lock = acquire_start_lock(&paths, contender, Duration::from_secs(5)).unwrap();
        assert!(matches!(lock, StartLock::Connected(_)));
        assert!(began.elapsed() < Duration::from_secs(2));
        listener.accept().unwrap();
    }

    #[test]
    fn startup_error_shows_only_this_start_s_log_lines() {
        let tmp = tempfile::tempdir().unwrap();
        let log = tmp.path().join("demid.log");
        fs::write(&log, "error: an older bad config\n").unwrap();
        let start = fs::metadata(&log).unwrap().len();
        fs::write(
            &log,
            "error: an older bad config\nerror: `result` is one of Demi's own tools\n",
        )
        .unwrap();
        let status = Command::new("sh").args(["-c", "exit 1"]).status().unwrap();
        let error = startup_exit_error(status, &log, start);
        assert!(
            error.contains("`result` is one of Demi's own tools"),
            "{error}"
        );
        assert!(!error.contains("older bad config"), "{error}");
    }

    #[test]
    fn timed_out_startup_kills_and_reaps_its_child() {
        let tmp = socket_test_dir();
        let paths = paths(&tmp);
        fs::create_dir_all(&paths.runtime).unwrap();
        let mut child = Command::new("sh")
            .args(["-c", "exec sleep 60"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();

        let error = match wait_for_daemon(
            &paths,
            &mut child,
            &tmp.path().join("demid.log"),
            0,
            TEST_TIMEOUT,
        ) {
            Ok(_) => panic!("unexpected daemon startup"),
            Err(error) => error,
        };
        assert!(error.contains("did not start"), "{error}");
        assert!(
            child.try_wait().unwrap().is_some(),
            "startup child was not reaped"
        );
    }

    #[test]
    fn reachable_daemon_is_not_killed_during_startup_cleanup() {
        let tmp = socket_test_dir();
        let paths = paths(&tmp);
        fs::create_dir_all(&paths.runtime).unwrap();
        let listener = UnixListener::bind(paths.socket()).unwrap();
        let (accepted_tx, accepted_rx) = mpsc::channel();
        let daemon = thread::spawn(move || {
            let (_stream, _) = listener.accept().unwrap();
            accepted_tx.send(()).unwrap();
        });
        let mut child = Command::new("sh")
            .args(["-c", "exec sleep 60"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();

        let client = wait_for_daemon(
            &paths,
            &mut child,
            &PathBuf::from("unused"),
            0,
            TEST_TIMEOUT,
        )
        .unwrap();
        drop(client);
        accepted_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        daemon.join().unwrap();
        // wait_for_daemon intentionally leaves the child alone once a daemon
        // socket is reachable; clean up this test's fake child explicitly.
        stop_child(&mut child);
        assert!(child.try_wait().unwrap().is_some());
    }
}
