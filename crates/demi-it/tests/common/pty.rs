//! PTY and terminal-emulation helpers for the end-to-end TUI tests.
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use nix::poll::{PollFd, PollFlags, poll};
use nix::sys::signal::{Signal, kill, killpg};
use nix::unistd::Pid;
use portable_pty::{Child, ChildKiller, CommandBuilder, MasterPty, PtySize};
use serde_json::{Value, json};

use crate::common::{BIN, World};

const READ_POLL: Duration = Duration::from_millis(25);
const MAX_OUTPUT: usize = 16 * 1024 * 1024;
pub const ESC: &[u8] = b"\x1b[27u";
pub struct TuiPty {
    master: Option<Box<dyn MasterPty + Send>>,
    writer: Option<Box<dyn Write + Send>>,
    reader: Option<mpsc::Receiver<io::Result<Vec<u8>>>>,
    reader_thread: Option<JoinHandle<()>>,
    cancel_reader: Arc<AtomicBool>,
    reader_done: bool,
    child: Box<dyn Child + Send + Sync>,
    killer: Box<dyn ChildKiller + Send + Sync>,
    pid: i32,
    parser: vt100::Parser,
    bytes: Vec<u8>,
    rows: u16,
    cols: u16,
}

impl TuiPty {
    pub fn spawn(world: &World, rows: u16, cols: u16, env: &[(&str, &str)]) -> Self {
        Self::spawn_with_pixels(world, rows, cols, 0, 0, env)
    }

    pub fn spawn_in(world: &World, cwd: &Path, rows: u16, cols: u16) -> Self {
        Self::open(world, Some(cwd), rows, cols, 0, 0, &[])
    }

    pub fn spawn_with_pixels(
        world: &World,
        rows: u16,
        cols: u16,
        pixel_width: u16,
        pixel_height: u16,
        env: &[(&str, &str)],
    ) -> Self {
        Self::open(world, None, rows, cols, pixel_width, pixel_height, env)
    }

    fn open(
        world: &World,
        cwd: Option<&Path>,
        rows: u16,
        cols: u16,
        pixel_width: u16,
        pixel_height: u16,
        env: &[(&str, &str)],
    ) -> Self {
        let system = portable_pty::native_pty_system();
        let pair = system
            .openpty(PtySize {
                rows,
                cols,
                pixel_width,
                pixel_height,
            })
            .expect("open PTY");
        let base = world.cmd(BIN);
        let mut command = CommandBuilder::new(BIN);
        command.env_clear();
        for (key, value) in base.get_envs() {
            if let Some(value) = value {
                command.env(key, value);
            } else {
                command.env_remove(key);
            }
        }
        // Keep the normal eager startup in the graphics journeys.
        if pixel_width == 0 {
            command.env("DEMI_IT_LAZY_SYNTAX", "1");
        }
        if let Some(cwd) = cwd.or(base.get_current_dir()) {
            command.cwd(cwd);
        }
        for (key, value) in env {
            command.env(key, value);
        }

        let master_fd = pair.master.as_raw_fd().expect("Unix PTY master");
        // SAFETY: the live master owns master_fd while we duplicate it; the
        // poll thread then owns its own FD and can finish independently.
        #[allow(
            unsafe_code,
            reason = "portable-pty exposes only a raw master fd; duplicate it while the master is alive"
        )]
        let poll_fd = unsafe { BorrowedFd::borrow_raw(master_fd) }
            .try_clone_to_owned()
            .expect("duplicate PTY fd");
        let mut reader = pair.master.try_clone_reader().expect("PTY reader");
        let writer = pair.master.take_writer().expect("PTY writer");
        let child = pair.slave.spawn_command(command).expect("spawn TUI");
        let pid = child.process_id().expect("PTY child pid") as i32;
        let killer = child.clone_killer();
        let (tx, rx) = mpsc::sync_channel(256);
        let cancel_reader = Arc::new(AtomicBool::new(false));
        let cancelled = cancel_reader.clone();
        let reader_thread = thread::spawn(move || {
            let mut buffer = [0_u8; 16 * 1024];
            let mut fds = [PollFd::new(poll_fd.as_fd(), PollFlags::POLLIN)];
            while !cancelled.load(Ordering::Relaxed) {
                match poll(&mut fds, READ_POLL.as_millis() as u16) {
                    Ok(0) | Err(nix::errno::Errno::EINTR) => continue,
                    Ok(_) => (),
                    Err(error) => {
                        let _ = tx.send(Err(error.into()));
                        break;
                    }
                }
                match reader.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(count) => {
                        if tx.send(Ok(buffer[..count].to_vec())).is_err() {
                            break;
                        }
                    }
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    Err(error) if error.raw_os_error() == Some(nix::errno::Errno::EIO as i32) => {
                        break;
                    }
                    Err(error) => {
                        let _ = tx.send(Err(error));
                        break;
                    }
                }
            }
        });
        drop(pair.slave);

        Self {
            master: Some(pair.master),
            writer: Some(writer),
            reader: Some(rx),
            reader_thread: Some(reader_thread),
            cancel_reader,
            reader_done: false,
            child,
            killer,
            pid,
            parser: vt100::Parser::new(
                std::num::NonZeroU16::new(rows).unwrap(),
                std::num::NonZeroU16::new(cols).unwrap(),
                256,
            ),
            bytes: Vec::new(),
            rows,
            cols,
        }
    }

    #[allow(dead_code, reason = "shared with suites that open a fixed-size PTY")]
    pub fn resize(&mut self, rows: u16, cols: u16) {
        let size = PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        };
        self.master
            .as_ref()
            .expect("live PTY")
            .resize(size)
            .expect("resize PTY");
        self.parser
            .set_size(rows.try_into().unwrap(), cols.try_into().unwrap());
        self.rows = rows;
        self.cols = cols;
    }

    pub fn key(&mut self, bytes: &[u8]) {
        self.send(bytes);
        self.collect(Duration::from_millis(50));
    }

    pub fn send(&mut self, bytes: &[u8]) {
        self.writer
            .as_mut()
            .expect("live PTY master")
            .write_all(bytes)
            .expect("write terminal input");
    }

    pub fn paste(&mut self, bytes: &[u8]) {
        let mut bracketed = Vec::with_capacity(bytes.len() + 12);
        bracketed.extend_from_slice(b"\x1b[200~");
        bracketed.extend_from_slice(bytes);
        bracketed.extend_from_slice(b"\x1b[201~");
        self.key(&bracketed);
    }

    pub fn collect(&mut self, duration: Duration) {
        let end = Instant::now() + duration;
        loop {
            let now = Instant::now();
            if now >= end {
                break;
            }
            let reader = self.reader.as_ref().expect("PTY reader receiver");
            match reader.recv_timeout((end - now).min(READ_POLL)) {
                Ok(Ok(bytes)) => {
                    self.parser.process(&bytes);
                    assert!(
                        self.bytes.len() + bytes.len() <= MAX_OUTPUT,
                        "TUI PTY output exceeded {MAX_OUTPUT} bytes"
                    );
                    self.bytes.extend_from_slice(&bytes);
                }
                Ok(Err(error)) => panic!("read PTY output: {error}"),
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if self.child.try_wait().ok().flatten().is_some() {
                        break;
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    self.reader_done = true;
                    break;
                }
            }
        }
    }

    pub fn wait_for(
        &mut self,
        label: &str,
        timeout: Duration,
        mut predicate: impl FnMut(&Self) -> bool,
    ) {
        let end = Instant::now() + timeout;
        while Instant::now() < end {
            if predicate(self) {
                return;
            }
            self.collect(READ_POLL);
        }
        panic!("timed out waiting for {label}; screen:\n{}", self.screen());
    }

    pub fn wait_exit(&mut self, timeout: Duration) -> portable_pty::ExitStatus {
        let end = Instant::now() + timeout;
        loop {
            if let Some(status) = self.child.try_wait().expect("poll PTY child") {
                self.drain_until_eof(Duration::from_secs(2));
                return status;
            }
            assert!(
                Instant::now() < end,
                "TUI did not exit; screen:\n{}",
                self.screen()
            );
            if self.reader.is_some() {
                self.collect(READ_POLL);
            } else {
                thread::sleep(READ_POLL);
            }
        }
    }

    /// Close every master-side handle, including the reader's duplicates.
    /// The OS (not the test) sends the TUI its terminal hangup.
    pub fn hangup(mut self) {
        self.close_reader();
        self.writer.take();
        self.master.take();
        self.wait_exit(Duration::from_secs(8));
    }

    /// Teardown may discard local work if the TUI explicitly warns about
    /// losing it. Tests of quit itself should send the chord and assert the
    /// intended immediate exit or warning instead of using this helper.
    pub fn quit(&mut self) -> portable_pty::ExitStatus {
        self.send(&[ESC, ESC, b" q"].concat());
        let timeout = Duration::from_secs(8);
        let end = Instant::now() + timeout;
        while Instant::now() < end && self.child.try_wait().unwrap().is_none() {
            if self.shown("Quit Demi?") && self.shown("q quit TUI") {
                self.send(b"q");
                break;
            }
            self.collect(READ_POLL);
        }
        let status = self.wait_exit(end.saturating_duration_since(Instant::now()));
        assert!(
            status.success(),
            "TUI exit: {status}; screen:\n{}",
            self.screen()
        );
        status
    }

    fn drain_until_eof(&mut self, timeout: Duration) {
        let end = Instant::now() + timeout;
        while !self.reader_done && Instant::now() < end {
            self.collect(READ_POLL);
        }
    }

    pub fn signal(&mut self, signal: Signal) {
        assert!(
            self.child.try_wait().unwrap().is_none(),
            "PTY child already exited"
        );
        kill(Pid::from_raw(self.pid), signal).expect("signal PTY child");
    }

    pub fn expect_signal_exit(&mut self, signal: Signal) {
        self.signal(signal);
        let status = self.wait_exit(Duration::from_secs(8));
        // Unix wait status encodes a signal termination as the signal number
        // (without the core-dump bit). Have portable-pty translate it so its
        // label is compared without depending on the platform's wording.
        use std::os::unix::process::ExitStatusExt;
        let expected =
            portable_pty::ExitStatus::from(std::process::ExitStatus::from_raw(signal as i32));
        assert_eq!(status.signal(), expected.signal(), "{status}");
    }

    pub fn stop(&mut self) {
        // While the child remains unreaped its PID still identifies this
        // test session. Never signal its numeric group after reaping.
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = killpg(Pid::from_raw(self.pid), Signal::SIGKILL);
            let _ = self.killer.kill();
            let _ = self.child.wait();
        }
    }

    #[allow(dead_code, reason = "used by the native panel PTY suite")]
    pub fn cursor_cell(&self) -> Option<(u16, u16)> {
        let screen = self.parser.screen();
        (!screen.hide_cursor()).then(|| screen.cursor_position())
    }

    /// Check actual painted cells, not a heading repeated elsewhere on screen.
    pub fn selected_text(&self, row: usize, line: &str, heading: &str) -> bool {
        use unicode_width::UnicodeWidthStr;
        let Some((prefix, _)) = line.split_once(heading) else {
            return false;
        };
        let x = prefix.width();
        (x..x + heading.width()).all(|col| {
            self.parser
                .screen()
                .cell(row as u16, col as u16)
                .is_some_and(|c| c.inverse())
        })
    }

    /// The short, single-line editor in the completion journey. A historical
    /// echo, a popup candidate or an invisible trailing space isn't this draft.
    pub fn inserting(&self, expected: &str) -> bool {
        use unicode_width::UnicodeWidthStr;
        let Some((y, x)) = self.cursor_cell() else {
            return false;
        };
        // This journey has no held/queued rows below the one-line draft.
        // The borderless composer begins at column zero and the mode lives
        // in the shell footer, not the editor's old bottom border.
        if y == 0 || y + 2 != self.rows || x as usize != expected.width() {
            return false;
        }
        let rows = self.screen_rows();
        rows[y as usize - 1].contains("────")
            && rows[y as usize + 1].split_whitespace().next() == Some("INSERT")
            && rows[y as usize].trim_end() == expected
    }

    pub fn cell(&self, row: usize, col: usize) -> Option<&vt100::Cell> {
        self.parser.screen().cell(row as u16, col as u16)
    }

    pub fn syntax_colors_differ(&self, code: &str, left: usize, right: usize) -> bool {
        use unicode_width::UnicodeWidthStr;
        self.screen_rows().iter().enumerate().any(|(row, line)| {
            let Some((prefix, _)) = line.split_once(code) else {
                return false;
            };
            let cell = |offset| self.cell(row, prefix.width() + offset);
            matches!((cell(left),cell(right)), (Some(a), Some(b)) if a.fgcolor()!=b.fgcolor())
        })
    }

    pub fn screen(&self) -> String {
        self.screen_rows().join("\n")
    }

    pub fn screen_rows(&self) -> Vec<String> {
        self.parser
            .screen()
            .rows(0, self.cols)
            .take(usize::from(self.rows))
            .map(|row| format!("{row:<width$}", width = usize::from(self.cols)))
            .collect()
    }

    /// In chat the model may wrap onto its own row. Match the usage ratio in
    /// the header, not a state word echoed in the transcript or composer.
    pub fn current_chat_telemetry(&self) -> Option<String> {
        self.screen_rows().into_iter().skip(2).take(2).find(|row| {
            row.split_once(" · ")
                .is_some_and(|(ratio, _)| ratio.contains('/') && !ratio.contains(' '))
                && !row.contains(" · stale")
        })
    }

    pub fn footer(&self) -> String {
        self.screen_rows()
            .last()
            .cloned()
            .unwrap_or_default()
            .trim_end()
            .to_owned()
    }

    pub fn shown(&self, text: &str) -> bool {
        self.screen().contains(text)
    }

    pub fn output(&self) -> &[u8] {
        &self.bytes
    }

    pub fn output_contains(&self, bytes: &[u8]) -> bool {
        self.bytes
            .windows(bytes.len())
            .any(|window| window == bytes)
    }

    pub fn quiet(&mut self, period: Duration) -> bool {
        let before = self.bytes.len();
        self.collect(period);
        self.bytes.len() == before
    }

    pub fn tty_name(&self) -> PathBuf {
        self.master
            .as_ref()
            .expect("live PTY master")
            .tty_name()
            .expect("PTY slave name")
    }

    fn close_reader(&mut self) {
        // Neither a retained slave handle nor a full output buffer may keep
        // the reader alive during panic cleanup.
        self.cancel_reader.store(true, Ordering::Relaxed);
        self.reader.take();
        if let Some(reader) = self.reader_thread.take() {
            let _ = reader.join();
        }
        self.reader_done = true;
    }
}

impl Drop for TuiPty {
    fn drop(&mut self) {
        self.stop();
        self.close_reader();
    }
}

pub fn terminal_mode(world: &World, tty: &Path) -> String {
    let mut command = world.cmd("stty");
    command.arg("-a").stdin(Stdio::from(
        File::open(tty).expect("open PTY slave for stty"),
    ));
    let output = command.output().expect("run stty on PTY");
    assert!(
        output.status.success(),
        "stty failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

pub struct ScriptedPeer {
    shared: Arc<PeerShared>,
    server: Option<JoinHandle<()>>,
}

struct PeerShared {
    state: Mutex<PeerState>,
    changed: Condvar,
    write_lock: Mutex<()>,
    stopping: AtomicBool,
    connections: Mutex<Vec<UnixStream>>,
    handlers: Mutex<Vec<JoinHandle<()>>>,
}

struct PeerState {
    mode: String,
    root: PathBuf,
    calls: Vec<String>,
    // Recorded inside the scripted branch, before any gate or reply.
    routed: Vec<(&'static str, Value)>,
    requests: Vec<Value>,
    entries: Vec<Value>,
    subscribers: Vec<UnixStream>,
    sequence: u64,
    released: bool,
    interrupt_released: bool,
    control_released: [bool; 2],
    interrupted: bool,
    write_count: usize,
}

impl PeerState {
    fn routed_params(&self, method: &str) -> impl Iterator<Item = &Value> {
        self.routed
            .iter()
            .filter_map(move |(name, params)| (*name == method).then_some(params))
    }

    fn record(&mut self, method: &'static str, params: &Value) {
        self.routed.push((method, params.clone()));
    }
}

impl ScriptedPeer {
    pub fn start(world: &World, mode: &str) -> Self {
        let root = world.runtime();
        fs::create_dir_all(&root).expect("create runtime directory");
        let socket = root.join("demid.sock");
        let _ = fs::remove_file(&socket);
        let listener = UnixListener::bind(socket).expect("bind fake daemon socket");
        listener
            .set_nonblocking(true)
            .expect("nonblocking listener");
        let mut entries = Vec::new();
        if mode.starts_with("graphics") {
            let image = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==";
            entries = vec![
                json!({"at":1,"update":{"sessionUpdate":"user_message_chunk","messageId":"u1","content":{"type":"text","text":"look at this"}}}),
                json!({"at":1,"update":{"sessionUpdate":"user_message_chunk","messageId":"u1","content":{"type":"image","data":image,"mimeType":"image/png"}}}),
                json!({"at":2,"update":{"sessionUpdate":"agent_message_chunk","messageId":"m1","content":{"type":"text","text":"Diagram:\n\n```mermaid\nflowchart LR\n  A[Start] --> B[Done]\n```\n"}}}),
            ];
        }
        let shared = Arc::new(PeerShared {
            state: Mutex::new(PeerState {
                mode: mode.to_owned(),
                root,
                calls: Vec::new(),
                routed: Vec::new(),
                requests: match mode {
                    // Different agents: replace the draft rather than carry it
                    // over when request A closes.
                    "inbox" => vec![Self::text_request("A", "w1"), Self::text_request("B", "w2")],
                    "cancel" | "inbox-help" => vec![Self::text_request("B", "w2")],
                    _ => Vec::new(),
                },
                entries,
                subscribers: Vec::new(),
                sequence: 0,
                released: false,
                interrupt_released: false,
                control_released: [false; 2],
                interrupted: false,
                write_count: 0,
            }),
            changed: Condvar::new(),
            write_lock: Mutex::new(()),
            stopping: AtomicBool::new(false),
            connections: Mutex::new(Vec::new()),
            handlers: Mutex::new(Vec::new()),
        });
        let server_shared = shared.clone();
        let server = thread::spawn(move || {
            while !server_shared.stopping.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        // Accepted sockets can inherit the listener's nonblocking
                        // flag. The scripted handler waits for each full frame.
                        stream.set_nonblocking(false).expect("blocking peer stream");
                        if let Ok(clone) = stream.try_clone() {
                            server_shared.connections.lock().unwrap().push(clone);
                        }
                        let handler_shared = server_shared.clone();
                        let handle =
                            thread::spawn(move || serve_connection(handler_shared, stream));
                        server_shared.handlers.lock().unwrap().push(handle);
                    }
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            shared,
            server: Some(server),
        }
    }

    fn with_state<R>(&self, f: impl FnOnce(&PeerState) -> R) -> R {
        f(&self.shared.state.lock().unwrap())
    }

    pub fn call_count(&self, method: &str) -> usize {
        self.with_state(|state| state.calls.iter().filter(|call| *call == method).count())
    }

    pub fn calls(&self) -> Vec<String> {
        self.with_state(|state| state.calls.clone())
    }

    pub fn params_for(&self, method: &str) -> Vec<Value> {
        self.with_state(|state| state.routed_params(method).cloned().collect())
    }

    pub fn sent(&self) -> Vec<Value> {
        self.params_for("agents.send")
    }

    pub fn responses(&self) -> Vec<Value> {
        self.params_for("requests.respond")
    }

    pub fn interrupts(&self) -> Vec<Value> {
        self.params_for("agents.interrupt")
    }

    pub fn begins(&self) -> Vec<Value> {
        self.params_for("attach.begin")
    }

    pub fn ends(&self) -> Vec<Value> {
        self.params_for("attach.end")
    }

    pub fn controls(&self) -> Vec<Value> {
        self.params_for("agents.control")
    }

    #[allow(dead_code, reason = "only used by daemon.rs")]
    pub fn input_frames(&self) -> Vec<Value> {
        self.params_for("settled input on feed")
    }

    pub fn writes_len(&self) -> usize {
        // The TUI can render a frame before send_json bumps the count. Wait
        // for any in-flight write to be counted before taking a sample.
        let _write = self.shared.write_lock.lock().unwrap();
        self.with_state(|state| state.write_count)
    }

    pub fn add_entry(&self, entry: Value) {
        self.shared.state.lock().unwrap().entries.push(entry);
    }

    pub fn disconnect_first_subscriber(&self) {
        let stream = self.with_state(|state| {
            state
                .subscribers
                .first()
                .and_then(|stream| stream.try_clone().ok())
        });
        if let Some(stream) = stream {
            let _ = stream.shutdown(std::net::Shutdown::Both);
        }
    }

    pub fn release(&self) {
        let mut state = self.shared.state.lock().unwrap();
        state.released = true;
        self.shared.changed.notify_all();
    }

    pub fn release_interrupt(&self) {
        let mut state = self.shared.state.lock().unwrap();
        state.interrupt_released = true;
        self.shared.changed.notify_all();
    }

    pub fn release_control(&self, index: usize) {
        let mut state = self.shared.state.lock().unwrap();
        state.control_released[index] = true;
        self.shared.changed.notify_all();
    }

    pub fn push_row(&self, mut row: Value) {
        self.push_notification("row", std::mem::take(&mut row));
    }

    pub fn open_request(&self, request: Value) {
        peer_open_request(&self.shared, request);
    }

    pub fn close_request(&self, id: &str) {
        peer_close_request(&self.shared, id);
    }

    pub fn text_request(id: &str, agent: &str) -> Value {
        json!({
            "id":id,
            "agentId":agent,
            "createdAt":1,
            "nativeId":id,
            "body":{"kind":"elicitation","request":{
                "mode":"form","sessionId":"s","message":format!("Compose reply {id}"),
                "requestedSchema":{"type":"object","properties":{"answer":{"type":"string","default":format!("default-{id}")}}}
            }}
        })
    }

    pub fn event(&self, agent: Value, value: Value) {
        peer_event(&self.shared, agent, value);
    }

    pub fn push_notification(&self, method: &str, params: Value) {
        peer_push(&self.shared, method, params);
    }
}

impl Drop for ScriptedPeer {
    fn drop(&mut self) {
        self.shared.stopping.store(true, Ordering::SeqCst);
        if let Some(server) = self.server.take() {
            let _ = server.join();
        }
        for stream in self.shared.connections.lock().unwrap().iter() {
            let _ = stream.shutdown(std::net::Shutdown::Both);
        }
        self.shared.changed.notify_all();
        let handlers = std::mem::take(&mut *self.shared.handlers.lock().unwrap());
        for handler in handlers {
            let _ = handler.join();
        }
    }
}

fn peer_open_request(shared: &Arc<PeerShared>, request: Value) {
    let agent = request["agentId"].clone();
    shared.state.lock().unwrap().requests.push(request.clone());
    peer_event(
        shared,
        agent,
        json!({"type":"interaction_open","data":request}),
    );
}

fn peer_close_request(shared: &Arc<PeerShared>, id: &str) {
    let request = {
        let mut state = shared.state.lock().unwrap();
        let index = state
            .requests
            .iter()
            .position(|request| request["id"] == id)
            .unwrap();
        state.requests.remove(index)
    };
    peer_event(
        shared,
        request["agentId"].clone(),
        json!({"type":"interaction_close","data":{"request_id":id,"outcome":"answered"}}),
    );
}

fn peer_event(shared: &Arc<PeerShared>, agent: Value, value: Value) {
    let params = {
        let mut state = shared.state.lock().unwrap();
        state.sequence += 1;
        json!({
            "agentId":agent,
            "cursor":{"launch":1,"seq":state.sequence,"idx":0},
            "at":state.sequence,
            "event":value
        })
    };
    peer_push(shared, "event", params);
}

fn peer_push(shared: &Arc<PeerShared>, method: &str, params: Value) {
    let streams = {
        let state = shared.state.lock().unwrap();
        state
            .subscribers
            .iter()
            .filter_map(|stream| stream.try_clone().ok())
            .collect::<Vec<_>>()
    };
    for stream in streams {
        let _ = send_json(shared, &stream, json!({"method":method,"params":params}));
    }
}

fn send_json(shared: &PeerShared, stream: &UnixStream, mut value: Value) -> io::Result<()> {
    value["jsonrpc"] = json!("2.0");
    let _lock = shared.write_lock.lock().unwrap();
    let mut writer = stream.try_clone()?;
    serde_json::to_writer(&mut writer, &value)?;
    writer.write_all(b"\n")?;
    writer.flush()?;
    shared.state.lock().unwrap().write_count += 1;
    Ok(())
}

fn wait_flag(shared: &PeerShared, test: impl Fn(&PeerState) -> bool) {
    let mut state = shared.state.lock().unwrap();
    while !test(&state) && !shared.stopping.load(Ordering::SeqCst) {
        let (next, _) = shared
            .changed
            .wait_timeout(state, Duration::from_millis(100))
            .unwrap();
        state = next;
    }
}

fn serve_connection(shared: Arc<PeerShared>, stream: UnixStream) {
    let reader = match stream.try_clone() {
        Ok(stream) => BufReader::new(stream),
        Err(_) => return,
    };
    let mut subscribed = false;
    for line in reader.lines() {
        let Ok(line) = line else { break };
        let Ok(request) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let Some(method) = request["method"].as_str() else {
            continue;
        };
        let id = request["id"].clone();
        let params = request.get("params").cloned().unwrap_or_else(|| json!({}));
        {
            let mut state = shared.state.lock().unwrap();
            state.calls.push(method.to_owned());
        }
        shared.changed.notify_all();

        let mode = shared.state.lock().unwrap().mode.clone();
        if mode == "hung" {
            wait_flag(&shared, |_| false);
            return;
        }

        let result = match method {
            "events.subscribe" => {
                if mode == "send-feed-gap" {
                    let state = shared.state.lock().unwrap();
                    if !state.subscribers.is_empty() && !state.released {
                        // Only the push link is unavailable. All reads and
                        // detached agents.send connections are still reachable.
                        let _ = stream.shutdown(std::net::Shutdown::Both);
                        return;
                    }
                }
                subscribed = true;
                let mut replay = None;
                {
                    let mut state = shared.state.lock().unwrap();
                    state
                        .subscribers
                        .push(stream.try_clone().expect("clone subscriber"));
                    if mode == "push" && state.subscribers.len() > 1 {
                        assert_eq!(params["since"]["w1"]["seq"], 1);
                        replay = state.entries.first().map(|entry| {
                            json!({"agentId":"w1","cursor":{"launch":1,"seq":1,"idx":0},"at":1,"event":{"type":"update","data":entry["update"]}})
                        });
                    }
                }
                if let Some(replay) = replay {
                    let _ = send_json(&shared, &stream, json!({"method":"event","params":replay}));
                }
                json!({})
            }
            "hello" => {
                let capabilities = if mode == "spinner" {
                    vec![
                        demi_protocol::chat::CAPABILITY,
                        demi_protocol::project::CAPABILITY,
                        demi_protocol::project::REPORTS_CAPABILITY,
                        demi_protocol::topics::TOPICS_CAPABILITY,
                    ]
                } else if mode == "feedback-panel-late" {
                    // This fixture serves the exact parent-board read while
                    // its command catalog is gated; do not change old peers.
                    vec!["boards.v1"]
                } else if mode == "compact-input" {
                    vec![demi_protocol::daemon::TUI_SETTLED_INPUT_CAPABILITY]
                } else if mode == "project-check-on-quit" {
                    vec![
                        demi_protocol::authority::AUTHORITY_CAPABILITY,
                        demi_protocol::project::LIGHTWEIGHT_PROJECTS_CAPABILITY,
                    ]
                } else if mode == "quiet-handback-lost-reply" {
                    vec![
                        demi_protocol::authority::AUTHORITY_CAPABILITY,
                        demi_protocol::authority::QUIET_HANDBACK_CAPABILITY,
                        demi_protocol::project::LIGHTWEIGHT_PROJECTS_CAPABILITY,
                    ]
                } else if matches!(mode.as_str(), "tree-before-park" | "shortcut-compact")
                    || mode.starts_with("resume-shortcut-")
                {
                    vec![demi_protocol::daemon::TREE_ELIGIBILITY_CAPABILITY]
                } else {
                    Vec::new()
                };
                json!({
                    "daemonVersion":"fixture",
                    "protocolVersion":params["protocolVersion"],
                    "capabilities":capabilities
                })
            }
            "director.ensure" => json!({"id":"w1","name":"w1"}),
            "agents.list" => peer_rows(&shared.state.lock().unwrap()),
            "requests.list" => {
                let result = {
                    let state = shared.state.lock().unwrap();
                    Value::Array(state.requests.clone())
                };
                if mode == "snapshot-race" {
                    let mut busy = peer_rows(&shared.state.lock().unwrap())[1].clone();
                    busy["status"] = json!("thinking");
                    peer_push(&shared, "row", busy);
                    peer_open_request(&shared, ScriptedPeer::text_request("R", "w2"));
                    thread::sleep(Duration::from_millis(500));
                }
                result
            }
            "transcript.get" => {
                let delay = {
                    let state = shared.state.lock().unwrap();
                    mode == "push" && state.subscribers.len() > 1
                };
                if delay {
                    thread::sleep(Duration::from_millis(150));
                }
                let state = shared.state.lock().unwrap();
                let mut entries = state.entries.clone();
                if delay {
                    // This marker is only in the replacement page; the PTY
                    // can use it to distinguish the applied page from the old frame.
                    entries.push(json!({"at":2,"update":{"sessionUpdate":"agent_message_chunk","messageId":"reconnected-page","content":{"type":"text","text":"PAGE_CAUGHT_UP"}}}));
                }
                json!({
                    "entries":entries,
                    "cursor":if state.sequence == 0 {Value::Null} else {json!({"launch":1,"seq":state.sequence,"idx":0})},
                    "before":null,
                    "unavailableLaunches":[]
                })
            }
            "boards.threads" if mode == "feedback-panel-late" => {
                json!({"items": [], "next": null})
            }
            "chat.state" if mode == "spinner" => {
                use demi_protocol::chat::{ChatBlockState, ChatState, ChatStateParams};

                let query: ChatStateParams = serde_json::from_value(params).unwrap();
                let state = shared.state.lock().unwrap();
                // Alternate the painted presentation at startup, after Send
                // and after Interrupt so the PTY can await every refresh.
                json!(ChatState {
                    all_activity: !state.released || state.interrupt_released,
                    blocks: query
                        .keys
                        .into_iter()
                        .map(|key| ChatBlockState {
                            key,
                            seen: None,
                            link: None,
                        })
                        .collect(),
                    topic_links: Vec::new(),
                    lead: None,
                })
            }
            "project.updateCheckpoints" if mode == "spinner" => json!([]),
            "agents.commands" => {
                if mode == "spinner" {
                    json!([
                        {"name":"name","source":"builtin","action":"name"},
                        {"name":"copy","source":"builtin","action":"copy"}
                    ])
                } else if mode == "compact-input" {
                    json!([{"name":"compact","source":"builtin","action":"compact"}])
                } else if mode == "feedback-panel-late" {
                    wait_flag(&shared, |state| state.released);
                    json!([{"name":"panel","source":"extension","action":"native_panel"}])
                } else if mode == "send-slash-gap" {
                    json!([{"name":"skill:review","source":"skill","action":"prompt"}])
                } else {
                    json!([])
                }
            }
            "tui.presence" if mode == "compact-input" && subscribed => {
                shared
                    .state
                    .lock()
                    .unwrap()
                    .record("settled input on feed", &request);
                // Input presence is a notification; the live feed must not
                // get a response frame for it.
                continue;
            }
            "agents.compact" if mode == "compact-input" => {
                wait_flag(&shared, |state| state.released);
                json!({"tokensBefore":10,"estimatedTokensAfter":2})
            }
            "agents.compact" if mode == "shortcut-compact" => {
                shared
                    .state
                    .lock()
                    .unwrap()
                    .record("agents.compact", &params);
                json!({"tokensBefore":10,"estimatedTokensAfter":2})
            }
            "agents.resume" if mode.starts_with("resume-shortcut-") => {
                shared
                    .state
                    .lock()
                    .unwrap()
                    .record("agents.resume", &params);
                json!({})
            }
            "agents.send" => {
                let lose_first_slash_receipt = {
                    let mut state = shared.state.lock().unwrap();
                    state.record("agents.send", &params);
                    mode == "send-slash-gap" && state.routed_params("agents.send").count() == 1
                };
                shared.changed.notify_all();
                if lose_first_slash_receipt {
                    wait_flag(&shared, |state| state.released);
                    let _ = stream.shutdown(std::net::Shutdown::Both);
                    return;
                }
                if matches!(mode.as_str(), "pending" | "spinner" | "feedback-recovery") {
                    wait_flag(&shared, |state| state.released);
                }
                if mode == "send-outcomes" {
                    let sent = shared
                        .state
                        .lock()
                        .unwrap()
                        .routed_params("agents.send")
                        .count();
                    if sent <= 3 {
                        let mut error = json!({"code":demi_protocol::daemon::RpcError::REFUSED, "message":"same reason"});
                        if sent == 1 {
                            error["noEffect"] = json!("not_attempted");
                        }
                        if sent == 2 {
                            error["noEffect"] = json!("refused");
                        }
                        let _ = send_json(&shared, &stream, json!({"id":id,"error":error}));
                        continue;
                    }
                }
                if mode == "issue-triage" {
                    let number = shared
                        .state
                        .lock()
                        .unwrap()
                        .routed_params("agents.send")
                        .count();
                    let message = format!(
                        "\ndiagnostic {number}\n{}tail-{number}",
                        "offscreen diagnostic line\n".repeat(32)
                    );
                    let error =
                        json!({"code":demi_protocol::daemon::RpcError::REFUSED, "message":message});
                    let _ = send_json(&shared, &stream, json!({"id":id,"error":error}));
                    continue;
                }
                if mode == "feedback-recovery" {
                    // The write reached the peer, but it never acknowledges it.
                    let _ = stream.shutdown(std::net::Shutdown::Both);
                    return;
                }
                json!("sent")
            }
            "agents.control" if mode == "spinner" => {
                let index = {
                    let mut state = shared.state.lock().unwrap();
                    let index = state.routed_params("agents.control").count();
                    state.record("agents.control", &params);
                    index
                };
                shared.changed.notify_all();
                wait_flag(&shared, |state| state.control_released[index]);
                if index == 1 {
                    let _ = send_json(
                        &shared,
                        &stream,
                        json!({"id":id,"error":{"code":-32000,"message":"spinner control refused"}}),
                    );
                    continue;
                }
                if params["action"]["kind"] == "copy_assistant_text" {
                    json!({"kind":"assistant_text","data":{"text":"response"}})
                } else {
                    json!({"kind":"session_name","data":{"name":"Spinner journey"}})
                }
            }
            "agents.interrupt" => {
                {
                    let mut state = shared.state.lock().unwrap();
                    state.record("agents.interrupt", &params);
                    state.interrupted = true;
                }
                shared.changed.notify_all();
                if mode == "spinner" {
                    wait_flag(&shared, |state| state.interrupt_released);
                    let row = peer_rows(&shared.state.lock().unwrap())[0].clone();
                    peer_push(&shared, "row", row);
                }
                json!({"cleared":[]})
            }
            "attach.begin" => {
                shared.state.lock().unwrap().record("attach.begin", &params);
                shared.changed.notify_all();
                if mode == "attach" {
                    wait_flag(&shared, |state| state.interrupted);
                } else {
                    wait_flag(&shared, |_| false);
                }
                let state = shared.state.lock().unwrap();
                json!({
                    "leaseId":"L1",
                    "argv":["touch",state.root.join("foreground-ran")],
                    "cwd":state.root,
                    "env":{},
                    "unsetEnv":[],
                    "zmxSession":"demi-w1-L1"
                })
            }
            "attach.end" => {
                shared.state.lock().unwrap().record("attach.end", &params);
                json!({"leaseId":"L1","state":"attached","zmxSession":"demi-w1-L1","startedAt":1,"notice":"fake notice"})
            }
            "project.handbackQuiet" if mode == "quiet-handback-lost-reply" => {
                shared
                    .state
                    .lock()
                    .unwrap()
                    .record("project.handbackQuiet", &params);
                shared.changed.notify_all();
                // The exact intent may have applied, but this reply is lost.
                let _ = stream.shutdown(std::net::Shutdown::Both);
                return;
            }
            "project.authority" if mode == "quiet-handback-lost-reply" => {
                let (authority, receipt) = {
                    let mut state = shared.state.lock().unwrap();
                    state.record("project.authority", &params);
                    if let Some(operation_id) = params["operationId"].as_str() {
                        let submitted = state.routed_params("project.handbackQuiet").next();
                        assert_eq!(
                            submitted.and_then(|p| p["operationId"].as_str()),
                            Some(operation_id),
                            "status must query the exact lost quiet operation"
                        );
                        let authority = json!({
                            "leadId":"w2","directorId":"w1","revision":2,"handler":"director"
                        });
                        let receipt = json!({
                            "operationId":operation_id,
                            "authority":authority,
                            "disposition":{"status":"applied"},
                            "noteStatus":null
                        });
                        (authority, receipt)
                    } else {
                        (
                            json!({
                                "leadId":"w2","directorId":"w1","revision":1,"handler":"owner"
                            }),
                            Value::Null,
                        )
                    }
                };
                json!({
                    "authority":authority,
                    "receipt":receipt,
                    "pendingRequests":[],
                    "confirmedOutcome":null
                })
            }
            "project.create" if mode == "project-check-on-quit" => {
                // An exact operation leaves the TUI, but its receipt is lost.
                shared
                    .state
                    .lock()
                    .unwrap()
                    .record("project.create", &params);
                let _ = stream.shutdown(std::net::Shutdown::Both);
                return;
            }
            "project.createStatus" if mode == "project-check-on-quit" => {
                shared
                    .state
                    .lock()
                    .unwrap()
                    .record("project.createStatus", &params);
                Value::Null
            }
            "requests.respond" => {
                shared
                    .state
                    .lock()
                    .unwrap()
                    .record("requests.respond", &params);
                let id = params["requestId"].as_str().unwrap_or_default().to_owned();
                peer_close_request(&shared, &id);
                json!({})
            }
            _ => json!({}),
        };

        let response = json!({"id":id,"result":result});
        let _ = send_json(&shared, &stream, response);
        shared.changed.notify_all();
    }
}

fn peer_rows(state: &PeerState) -> Value {
    if state.mode == "quiet-handback-lost-reply" {
        return json!([
            {"id":"w1","name":"w1","role":"director","depth":0,"parentId":null,
                "harness":"pi","cwd":state.root,"lifecycle":{"state":"running"},
                "status":"idle","openRequests":0},
            {"id":"w2","name":"Atlas","role":"worker","depth":1,"parentId":"w1",
                "harness":"pi","cwd":state.root,"lifecycle":{"state":"running"},
                "status":"idle","openRequests":0,
                "projectAuthority":{"leadId":"w2","directorId":"w1","revision":1,"handler":"owner"}}
        ]);
    }
    if state.mode.starts_with("resume-shortcut-") {
        let singleton = state.mode == "resume-shortcut-agent";
        let child_held = usize::from(state.mode == "resume-shortcut-branch");
        return json!([
            {"id":"w1","name":"w1","role":"director","depth":0,
                "harness":"pi","cwd":state.root,"lifecycle":{"state":if singleton { "interrupted" } else { "running" }},
                "status":"idle","openRequests":0,"held":usize::from(singleton)},
            {"id":"w2","name":"HeldChild","role":"worker","depth":1,"parentId":"w1",
                "harness":"pi","cwd":state.root,"lifecycle":{"state":"interrupted"},
                "status":"idle","openRequests":0,"held":child_held},
            {"id":"w3","name":"ParkedChild","role":"worker","depth":1,"parentId":"w1",
                "harness":"pi","cwd":state.root,"lifecycle":{"state":"parked"},
                "status":"idle","openRequests":0,"held":2}
        ]);
    }
    if matches!(
        state.mode.as_str(),
        "spinner" | "compact-input" | "project-check-on-quit"
    ) {
        return Value::Array(
            [("w1", "director", 0, None), ("w2", "director", 0, None), ("lead", "worker", 1, Some("w1")), ("deep", "worker", 2, Some("lead"))]
                .into_iter()
                .map(|(id, role, depth, parent)| json!({
                    "id":id,"name":id,"role":role,"depth":depth,"parentId":parent,
                    "harness":"pi","cwd":state.root,"lifecycle":{"state":"running"},"status":"idle","openRequests":0
                }))
                .collect(),
        );
    }
    if matches!(state.mode.as_str(), "narrow" | "tree-before-park") {
        return Value::Array(
            [("w1", "director", 0, Value::Null), ("w2", "worker", 1, json!("w1")), ("w3", "worker", 2, json!("w2")), ("solo", "worker", 0, Value::Null)]
                .into_iter()
                .map(|(id, role, depth, parent)| json!({
                    "id":id,"name":id,"role":role,"depth":depth,"parentId":parent,
                    "harness":"pi","cwd":state.root,
                    "lifecycle":{"state":if id == "w3" && state.mode == "tree-before-park" { "parked" } else { "running" }},
                    "status":"idle","openRequests":0
                }))
                .collect(),
        );
    }
    if state.mode == "mobile-wheel" {
        let root = [("w1".to_owned(), "director", None)];
        let directors = (0..24).map(|i| (format!("zroot-{i:02}"), "director", None));
        let workers = (0..24).map(|i| (format!("child-{i:02}"), "worker", Some("w1")));
        return Value::Array(
            root.into_iter()
                .chain(directors)
                .chain(workers)
                .map(|(id, role, parent)| {
                    json!({
                        "id":id,"name":id,"role":role,"depth":usize::from(parent.is_some()),
                        "parentId":parent,"harness":"pi","cwd":state.root,
                        "lifecycle":{"state":"running"},"status":"idle","openRequests":0
                    })
                })
                .collect(),
        );
    }
    if state.mode == "send-feed-gap" {
        let reconnecting = state
            .calls
            .iter()
            .filter(|call| *call == "events.subscribe")
            .count()
            > 1;
        return json!([{
            "id":"w1","name":"w1","role":"director","depth":0,"harness":"pi","cwd":state.root,
            "lifecycle":{"state":"running"},"status":"idle","openRequests":0,
            "held":usize::from(reconnecting)
        }]);
    }
    let ids: &[&str] = if state.mode == "help-mouse" {
        &["w1", "w2", "w3"]
    } else {
        &["w1", "w2"]
    };
    Value::Array(
        ids.iter()
            .map(|id| {
                json!({
                    "id":id,"name":id,"role":"worker","depth":0,"harness":"pi","cwd":state.root,
                    "lifecycle":{"state":"running"},"status":"idle","openRequests":0
                })
            })
            .collect(),
    )
}

pub fn wait_for_world(world: &World, name: &str, state: &str, timeout: Duration) {
    let end = Instant::now() + timeout;
    loop {
        let row = world.row(name);
        if row["lifecycle"]["state"] == state && (state != "running" || row["status"] == "idle") {
            return;
        }
        assert!(Instant::now() < end, "{name} never reached {state}: {row}");
        thread::sleep(Duration::from_millis(50));
    }
}

pub fn kill_pid(pid: i32, signal: Signal) {
    kill(Pid::from_raw(pid), signal).expect("signal process");
}
