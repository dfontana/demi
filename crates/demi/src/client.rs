//! A blocking JSON-RPC client for `demid.sock`, with daemon auto-start
//! (DESIGN §5 Start race and version skew).

use std::collections::VecDeque;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::net::Shutdown;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::net::UnixStream;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use demi_daemon::paths::Paths;
use demi_daemon::util::{Result, ctx};
use demi_protocol::PROTOCOL_VERSION;
use demi_protocol::daemon::{ClientKind, DesktopEnvironment, NotificationSettings, RpcError};
use demi_protocol::ids::AgentId;
use nix::errno::Errno;
use nix::fcntl::{Flock, FlockArg};
use serde_json::{Value, json};

const START_WAIT: Duration = Duration::from_secs(10);
const START_LOCK_WAIT: Duration = Duration::from_secs(10);
const START_POLL: Duration = Duration::from_millis(20);
const CHILD_CLEANUP_WAIT: Duration = Duration::from_secs(1);
const CALL_TIMEOUT: Duration = Duration::from_secs(30);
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
    ("attach.begin", Duration::from_secs(24 * 60 * 60)),
    // Pi compaction is a model call over the whole session; a long session
    // can take minutes.
    ("agents.compact", Duration::from_secs(10 * 60)),
];
const TIMEOUT_PREFIX: &str = "demid RPC timeout";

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

pub struct Client {
    r: UnixStream,
    w: UnixStream,
    read_buf: Vec<u8>,
    next: u64,
    timeouts: RpcTimeouts,
    poisoned: bool,
    /// Notifications read while awaiting a reply (subscribers only).
    notes: VecDeque<Value>,
    notification_settings: NotificationSettings,
}

impl Client {
    fn open(paths: &Paths) -> std::io::Result<Client> {
        Self::from_stream(UnixStream::connect(paths.socket())?, RpcTimeouts::default())
    }

    fn from_stream(stream: UnixStream, timeouts: RpcTimeouts) -> io::Result<Client> {
        Ok(Client {
            w: stream.try_clone()?,
            r: stream,
            read_buf: Vec::new(),
            next: 0,
            timeouts,
            poisoned: false,
            notes: VecDeque::new(),
            notification_settings: NotificationSettings::default(),
        })
    }

    /// Connects to a running daemon without starting one or saying hello.
    pub fn raw(paths: &Paths) -> Result<Client> {
        Self::open(paths).map_err(|_| "demid is not running".to_owned())
    }

    /// Connects and says hello, starting the daemon first if none is
    /// running. Concurrent clients serialize on `start.lock`, so at most
    /// one starts a daemon; the daemon itself holds `demid.lock`.
    pub fn connect(paths: &Paths) -> Result<Client> {
        Self::connect_as(paths, ClientKind::Cli)
    }

    /// TUI connection: reports its session environment and receives the
    /// daemon's configured notification preferences.
    pub fn connect_tui(paths: &Paths) -> Result<Client> {
        Self::connect_as(paths, ClientKind::Tui)
    }

    fn connect_as(paths: &Paths, kind: ClientKind) -> Result<Client> {
        let mut c = match Self::open(paths) {
            Ok(c) => c,
            Err(_) => start(paths)?,
        };
        c.hello_as(paths, kind)?;
        Ok(c)
    }

    pub(crate) fn notification_settings(&self) -> NotificationSettings {
        self.notification_settings
    }

    pub(crate) fn hello(&mut self, paths: &Paths) -> Result<()> {
        self.hello_as(paths, ClientKind::Cli)
    }

    fn hello_as(&mut self, paths: &Paths, kind: ClientKind) -> Result<()> {
        let mut hello = json!({"client": kind, "protocolVersion": PROTOCOL_VERSION});
        if kind == ClientKind::Tui {
            hello["desktopEnvironment"] = serde_json::to_value(DesktopEnvironment {
                dbus_session_bus_address: std::env::var("DBUS_SESSION_BUS_ADDRESS").ok(),
                display: std::env::var("DISPLAY").ok(),
                wayland_display: std::env::var("WAYLAND_DISPLAY").ok(),
                xdg_runtime_dir: std::env::var("XDG_RUNTIME_DIR").ok(),
            })
            .expect("desktop environment serializes");
        }
        if std::env::var_os("DEMI_SOCKET").as_deref() == Some(paths.socket().as_os_str())
            && let Some(agent_id) = std::env::var("DEMI_AGENT_ID")
                .ok()
                .filter(|id| !id.trim().is_empty())
        {
            hello["agentId"] = json!(agent_id);
        }
        let info = self.call("hello", hello).map_err(|e| {
            if e.contains("protocol") {
                format!("{e}\n(the running daemon is a different version)")
            } else {
                e
            }
        })?;
        self.notification_settings = info
            .get("notificationSettings")
            .cloned()
            .and_then(|value| serde_json::from_value(value).ok())
            .unwrap_or_default();
        Ok(())
    }

    /// Whether `error` came from this client's transport deadline rather
    /// than from the daemon. The connection that timed out is closed and the
    /// request was not retried, so a mutating call's outcome is unknown.
    pub fn is_timeout(error: &str) -> bool {
        error.starts_with(TIMEOUT_PREFIX)
    }

    /// The reply may take up to a day (see [`LONG_REPLIES`]). A timeout
    /// closes the connection without retrying; the intent stays with the
    /// daemon, and a later attach.begin reuses that lease instead of starting
    /// another writer.
    pub fn attach_begin(&mut self, id: &AgentId, force: bool) -> Result<Value> {
        self.call("attach.begin", json!({"id": id, "force": force}))
    }

    pub fn attach_end(&mut self, id: &AgentId, lease_id: &str) -> Result<Value> {
        self.call("attach.end", json!({"id": id, "leaseId": lease_id}))
    }

    pub fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        let (send, reply) = (self.timeouts.call, self.timeouts.reply(method));
        self.call_with_timeout(method, params, send, reply)
    }

    fn call_with_timeout(
        &mut self,
        method: &str,
        params: Value,
        send_timeout: Duration,
        reply_timeout: Duration,
    ) -> Result<Value> {
        if self.poisoned {
            return Err("demid connection is unusable after a transport failure".into());
        }
        self.next = self
            .next
            .checked_add(1)
            .ok_or_else(|| "demid RPC request id exhausted".to_owned())?;
        let id = self.next;
        // Start the deadline before serialization too, so a large request
        // cannot silently make the nominal transport bound meaningless.
        let started = Instant::now();
        let deadline = started + send_timeout;
        let req = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        let mut bytes = serde_json::to_vec(&req).map_err(ctx("encode request"))?;
        bytes.push(b'\n');
        if let Err(error) = write_until(&mut self.w, &bytes, deadline) {
            return Err(self.transport_error("sending", method, send_timeout, error));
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
                    return Err(self.transport_error("awaiting", method, reply_timeout, error));
                }
            };
            let v: Value = match serde_json::from_str(&line) {
                Ok(v) => v,
                Err(error) => {
                    self.close();
                    return Err(format!("bad reply: {error}"));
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
                return Err(e.message);
            }
            return Ok(v["result"].clone());
        }
    }

    /// The next notification after `events.subscribe`, waiting as long as it
    /// takes. An error means the connection is gone.
    pub fn notification(&mut self) -> Result<Value> {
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
        loop {
            if let Some(end) = self.read_buf.iter().position(|byte| *byte == b'\n') {
                let mut line: Vec<u8> = self.read_buf.drain(..=end).collect();
                line.pop(); // LF framing; serde_json accepts a preceding CR as whitespace.
                return String::from_utf8(line)
                    .map(Some)
                    .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error));
            }

            let remaining = deadline.map(remaining).transpose()?;
            self.r.set_read_timeout(remaining)?;
            let mut chunk = [0_u8; 8192];
            match self.r.read(&mut chunk) {
                Ok(0) if self.read_buf.is_empty() => return Ok(None),
                Ok(0) => {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "demid closed during a partial reply",
                    ));
                }
                Ok(count) => self.read_buf.extend_from_slice(&chunk[..count]),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            }
        }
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

    fn close(&mut self) {
        self.poisoned = true;
        let _ = self.r.shutdown(Shutdown::Both);
        let _ = self.w.shutdown(Shutdown::Both);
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
    demi_shim::private_dir(&paths.runtime)?;
    let f = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(paths.runtime.join("start.lock"))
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
    let log_path = paths.state.join("demid.log");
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
    let mut child = Command::new(exe)
        .arg("daemon")
        .stdin(Stdio::null())
        .stdout(log.try_clone().map_err(ctx("demid.log"))?)
        .stderr(log)
        .spawn()
        .map_err(ctx("start demid"))?;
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
            && !daemon_lock_held(paths)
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

fn daemon_lock_held(paths: &Paths) -> bool {
    let Ok(file) = OpenOptions::new().write(true).open(paths.lock()) else {
        return false;
    };
    matches!(
        Flock::lock(file, FlockArg::LockExclusiveNonblock),
        Err((_, error)) if error == Errno::EWOULDBLOCK
    )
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
    fn no_hello_reply_times_out_and_closes_the_partial_connection() {
        let tmp = tempfile::tempdir().unwrap();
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
            Client::from_stream(UnixStream::connect(paths.socket()).unwrap(), deadlines()).unwrap();
        let began = Instant::now();
        let error = client.hello(&paths).unwrap_err();
        let elapsed = began.elapsed();
        assert!(Client::is_timeout(&error), "{error}");
        assert!(error.contains("awaiting hello"), "{error}");
        assert!(error.contains("outcome may be unknown"), "{error}");
        assert!(elapsed < Duration::from_secs(2), "{elapsed:?}");
        assert!(client.poisoned);
        assert!(
            client
                .call("daemon.status", json!({}))
                .unwrap_err()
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
        let mut client = Client::from_stream(client_stream, deadlines()).unwrap();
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
        let mut client = Client::from_stream(client_stream, timeouts).unwrap();
        let result = client
            .call("agents.compact", json!({"id": "agent"}))
            .unwrap();
        assert_eq!(result["tokensBefore"], 9);
        assert!(!client.poisoned);
        daemon.join().unwrap();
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
        let mut client = Client::from_stream(client_stream, deadlines()).unwrap();
        let error = client.call("agents.stop", json!({})).unwrap_err();
        assert_eq!(error, "agent is stopping");
        assert!(!Client::is_timeout(&error));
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
        )
        .unwrap();
        let began = Instant::now();
        let error = client
            .attach_begin(&AgentId::from("agent"), false)
            .unwrap_err();
        assert!(Client::is_timeout(&error), "{error}");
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
        let mut client = Client::from_stream(client_stream, deadlines()).unwrap();
        let payload = "x".repeat(8 * 1024 * 1024);
        let began = Instant::now();
        let error = client
            .call("large", json!({"payload": payload}))
            .unwrap_err();
        let elapsed = began.elapsed();
        assert!(error.contains("RPC timeout"), "{error}");
        assert!(error.contains("sending large"), "{error}");
        assert!(Client::is_timeout(&error), "{error}");
        assert!(elapsed < Duration::from_secs(2), "{elapsed:?}");
        assert!(client.poisoned);
        assert!(
            client
                .call("large", json!({}))
                .unwrap_err()
                .contains("unusable")
        );
    }

    #[test]
    fn held_start_lock_times_out_with_temporary_paths() {
        let tmp = tempfile::tempdir().unwrap();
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
        let tmp = tempfile::tempdir().unwrap();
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
        let tmp = tempfile::tempdir().unwrap();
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
        let tmp = tempfile::tempdir().unwrap();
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
