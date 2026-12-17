//! Process and wire mechanics shared by the integration suites. Scenario
//! setup, Pi peer scripts, daemon startup/log conventions and assertions stay in
//! each suite. Compile this as a test module, not into the multicall binary.

use std::collections::VecDeque;
use std::ffi::OsStr;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use demi_protocol::PROTOCOL_VERSION;
use nix::sys::signal::{Signal, kill};
use nix::unistd::Pid;
use serde_json::{Value, json};
use tempfile::TempDir;

pub const BIN: &str = env!("CARGO_BIN_EXE_demi-it");
pub const WAIT: Duration = Duration::from_secs(15);

/// Explicit checkpoint for a peer's deferred output. The peer continues
/// reading stdin while the emission waits for release.
pub struct PiGate {
    path: PathBuf,
    label: String,
    listener: UnixListener,
    _dir: TempDir,
}

impl PiGate {
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Release is permission to emit, not an acknowledgment. Observe the
    /// resulting Demi event or state before sending a dependent request.
    pub fn release(self) {
        self.wait_for_peer().release();
    }

    /// Observe that the peer matched the RPC without releasing its output.
    pub fn wait_for_peer(&self) -> PiGateRelease {
        let mut accepted = None;
        assert!(
            wait(|| match self.listener.accept() {
                Ok((stream, _)) => {
                    accepted = Some(stream);
                    true
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => false,
                Err(error) => panic!("accept {}: {error}", self.path.display()),
            }),
            "no peer at gate {} ({})",
            self.label,
            self.path.display()
        );
        PiGateRelease(accepted.unwrap())
    }
}

pub struct PiGateRelease(UnixStream);

impl PiGateRelease {
    pub fn release(mut self) {
        self.0.write_all(&[1]).unwrap();
    }
}

pub struct World {
    tmp: TempDir,
    pub daemon: Option<Child>,
    pub starts: u32,
    /// Applied after the safe defaults, to every command built by this World.
    /// Attach suites explicitly select their own terminal/zmx fixtures here.
    pub extra_env: Vec<(String, String)>,
    /// Only CLI-started daemons need a status probe to discover their pid.
    /// Socket-only peers don't implement daemon status; managed daemons are reaped.
    probe_daemon_on_drop: bool,
    script_writes: std::sync::Mutex<()>,
}

impl World {
    pub fn sandbox() -> Self {
        // Some fixtures (including fake daemon and zmx peers) bind sockets
        // under the sandbox. Mirror Demi's short runtime root rather than
        // depending on TMPDIR fitting in sockaddr_un.
        let tmp = tempfile::Builder::new()
            .prefix("demi-it-")
            .tempdir_in("/tmp")
            .unwrap();
        for dir in ["home", "work"] {
            fs::create_dir(tmp.path().join(dir)).unwrap();
        }
        fs::write(
            tmp.path().join("jj.toml"),
            "[user]\nname = \"Test\"\nemail = \"test@example.invalid\"\n",
        )
        .unwrap();
        let world = Self {
            tmp,
            daemon: None,
            starts: 0,
            extra_env: Vec::new(),
            probe_daemon_on_drop: true,
            script_writes: std::sync::Mutex::new(()),
        };
        for role in ["worker", "director"] {
            world.scripted_role(role, json!({"reusable":pi_telemetry(),"cases":[]}));
        }
        world
    }

    /// Select a wire script for worker launches. Set before launching, or
    /// replace while no worker using it is live.
    pub fn scripted(&self, script: Value) {
        self.scripted_role("worker", script);
    }

    pub fn scripted_role(&self, role: &str, script: Value) {
        let _guard = self.script_writes.lock().unwrap();
        self.write_script(role, &script);
    }

    /// Register one explicit scenario; any matching peer may consume it once
    /// per process. Tests needing different replies for the same request must
    /// give the agents (or launches) different script files.
    pub fn expect_case(&self, role: &str, steps: Vec<Value>) {
        let _guard = self.script_writes.lock().unwrap();
        let mut script: Value =
            serde_json::from_slice(&fs::read(self.path(&format!("{role}.json"))).unwrap()).unwrap();
        script["cases"]
            .as_array_mut()
            .expect("declare cases rather than ordered steps")
            .push(json!(steps));
        self.write_script(role, &script);
    }

    pub fn expect_prompt(&self, input: &str, output: &str) {
        self.expect_case("worker", vec![pi_text_exchange(input, output)]);
    }

    pub fn pi_gate(&self, label: &str) -> PiGate {
        // Keep the socket shorter than Unix's sockaddr_un limit even with
        // macOS's long default temporary directory.
        let dir = tempfile::Builder::new()
            .prefix("demi-g")
            .tempdir_in("/tmp")
            .unwrap();
        let path = dir.path().join("s");
        let listener = UnixListener::bind(&path).unwrap();
        listener.set_nonblocking(true).unwrap();
        PiGate {
            path,
            label: label.into(),
            listener,
            _dir: dir,
        }
    }

    fn write_script(&self, role: &str, script: &Value) {
        assert!(matches!(role, "worker" | "director"));
        demi_it::scripted_pi::validate_script(script)
            .unwrap_or_else(|error| panic!("{role} script: {error}"));
        let temp = self.path(&format!("{role}.tmp"));
        fs::write(&temp, script.to_string()).unwrap();
        fs::rename(temp, self.path(&format!("{role}.json"))).unwrap();
    }

    /// Close stdin through Demi's normal park path so the peer can check
    /// missing final steps as well as unexpected traffic after the last reply.
    pub fn check_script_exit(&self, name: &str) {
        let row = self.row(name);
        let id = row["id"].as_str().unwrap();
        let agent_dir = self.agent_dir(id);
        assert!(
            !agent_dir.join("exit.1.json").exists(),
            "first launch already exited"
        );
        self.ok(&["agent", "stop", name]);
        self.assert_script_exit(id, 1);
        assert!(
            !agent_dir.join("events.2.log").exists(),
            "unexpected relaunch"
        );
    }

    pub fn assert_script_exit(&self, id: &str, launch: u32) {
        let agent_dir = self.agent_dir(id);
        let exit = agent_dir.join(format!("exit.{launch}.json"));
        assert!(wait(|| exit.is_file()), "missing exit receipt: {exit:?}");
        let value: Value = serde_json::from_slice(&fs::read(exit).unwrap()).unwrap();
        assert_eq!(
            value["code"],
            0,
            "script exit {value}: {}",
            fs::read_to_string(agent_dir.join(format!("stderr.{launch}.log"))).unwrap_or_default()
        );
    }

    /// A fake socket peer (or a directly managed daemon), never a CLI autostart.
    pub fn socket_only() -> Self {
        let mut world = Self::sandbox();
        world.probe_daemon_on_drop = false;
        world
    }

    pub fn path(&self, path: &str) -> PathBuf {
        self.tmp.path().join(path)
    }

    /// Write the whole `config.toml`.
    pub fn config(&self, toml: impl AsRef<[u8]>) {
        let dir = self.path("home/config/demi");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("config.toml"), toml).unwrap();
    }

    pub fn runtime(&self) -> PathBuf {
        self.path("rt")
    }

    pub fn agent_dir(&self, id: &str) -> PathBuf {
        self.path("home/state/demi/agents").join(id)
    }

    pub fn env(&self, command: &mut Command) {
        let home = self.path("home");
        command
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", &home)
            .env("XDG_STATE_HOME", home.join("state"))
            .env("XDG_DATA_HOME", home.join("data"))
            .env("XDG_CONFIG_HOME", home.join("config"))
            .env("DEMI_RUNTIME_DIR", self.runtime())
            .env("DEMI_PI_COMMAND", json!([BIN, "scripted-pi"]).to_string())
            .env("DEMI_TEST_SCRIPTS", self.path(""))
            // An absolute, nonexistent command: PATH can never find the owner's zmx.
            .env("DEMI_ZMX_COMMAND", json!([self.path("no-zmx")]).to_string())
            .env("JJ_CONFIG", self.path("jj.toml"))
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .envs(self.extra_env.iter().map(|(key, value)| (key, value)))
            .current_dir(self.path("work"));
    }

    pub fn cmd(&self, program: impl AsRef<OsStr>) -> Command {
        let mut command = Command::new(program);
        self.env(&mut command);
        command
    }

    pub fn demi(&self, args: &[&str]) -> Output {
        self.cmd(BIN).args(args).output().unwrap()
    }

    pub fn ok(&self, args: &[&str]) -> String {
        let output = self.demi(args);
        assert!(
            output.status.success(),
            "demi {args:?}: {}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    }

    /// `demi` run in `dir` as agent `agent_id`, asserting success.
    pub fn demi_as(&self, dir: &Path, agent_id: &str, args: &[&str]) -> String {
        let output = self
            .cmd(BIN)
            .current_dir(dir)
            .env("DEMI_AGENT_ID", agent_id)
            .env("DEMI_SOCKET", self.runtime().join("demid.sock"))
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "demi {args:?} as {agent_id}: {}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    }

    pub fn rows(&self) -> Vec<Value> {
        serde_json::from_str(&self.ok(&["agent", "ls", "--json"])).unwrap()
    }

    pub fn row(&self, name: &str) -> Value {
        self.rows()
            .into_iter()
            .find(|row| row["name"] == name)
            .unwrap_or_else(|| panic!("no agent {name}"))
    }

    pub fn until(&self, name: &str, what: &str, predicate: impl Fn(&Value) -> bool) -> Value {
        let end = Instant::now() + WAIT;
        let mut last = Value::Null;
        while Instant::now() < end {
            last = self.row(name);
            if predicate(&last) {
                return last;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("{name} never {what}: {last}");
    }

    pub fn idle(&self, name: &str) -> Value {
        self.until(name, "idle", |row| {
            row["lifecycle"]["state"] == "running" && row["status"] == "idle"
        })
    }

    pub fn jj(&self, dir: &Path, args: &[&str]) -> String {
        let output = self
            .cmd("jj")
            .current_dir(dir)
            .arg("--config=snapshot.auto-update-stale=false")
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "jj {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    }

    /// A colocated jj repo `work/<name>` with one committed `file`; `bookmark`
    /// also creates `main` at that commit.
    pub fn init_repo(&self, name: &str, file: &str, contents: &str, bookmark: bool) -> PathBuf {
        let repo = self.path(&format!("work/{name}"));
        self.jj(
            &self.path("work"),
            &["git", "init", "--colocate", repo.to_str().unwrap()],
        );
        fs::write(repo.join(file), contents).unwrap();
        self.jj(&repo, &["commit", "-m", "base"]);
        if bookmark {
            self.jj(&repo, &["bookmark", "create", "main", "-r", "@-"]);
        }
        repo
    }

    /// Spawn `demi daemon` with `extra_env` on top of the World's environment,
    /// stderr to a numbered log, and wait for its socket.
    pub fn start_daemon(&mut self, extra_env: &[(&str, &str)]) {
        self.start_daemon_with_entry("daemon", extra_env);
    }

    /// For eligibility and completed push sweeps, not real-clock witnesses.
    pub fn start_with_checks(&mut self) {
        self.start_daemon_with_entry("__daemon-checks", &[]);
    }

    pub fn start_daemon_with_entry(&mut self, entry: &str, extra_env: &[(&str, &str)]) {
        self.starts += 1;
        let log = fs::File::create(self.path(&format!("daemon.{}.log", self.starts))).unwrap();
        let mut command = self.cmd(BIN);
        command
            .arg(entry)
            .envs(extra_env.iter().copied())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(log);
        self.daemon = Some(command.spawn().unwrap());
        let socket = self.runtime().join("demid.sock");
        assert!(
            wait(|| UnixStream::connect(&socket).is_ok()),
            "daemon did not start: {}",
            self.daemon_logs()
        );
    }

    /// Every `start_daemon` stderr log, in start order.
    pub fn daemon_logs(&self) -> String {
        (1..=self.starts)
            .map(|n| fs::read_to_string(self.path(&format!("daemon.{n}.log"))).unwrap_or_default())
            .collect()
    }

    pub fn client(&self) -> Client {
        Client::new(&self.runtime().join("demid.sock"))
    }

    pub fn agent_client(&self, agent_id: &str) -> Client {
        let mut client = Client::connect(&self.runtime().join("demid.sock"));
        client.ok(
            "hello",
            json!({"client":"bridge", "protocolVersion":PROTOCOL_VERSION, "agentId":agent_id}),
        );
        client
    }

    pub fn daemon_pid(&self) -> Option<i32> {
        let output = self.demi(&["daemon", "status"]);
        String::from_utf8_lossy(&output.stdout)
            .split("pid ")
            .nth(1)?
            .split(',')
            .next()?
            .parse()
            .ok()
    }

    /// `kill -9`: the writer guard, not the daemon, must reap headless Pi.
    pub fn kill_daemon(&mut self) {
        if let Some(mut child) = self.daemon.take() {
            child.kill().unwrap();
            child.wait().unwrap();
        }
    }

    pub fn stop_daemon(&mut self) {
        self.ok(&["daemon", "stop"]);
        if let Some(mut child) = self.daemon.take() {
            assert!(child.wait().unwrap().success());
        }
    }

    pub fn restart(&mut self) {
        self.stop_daemon();
        self.start_daemon(&[]);
    }
}

impl Drop for World {
    fn drop(&mut self) {
        if std::thread::panicking() {
            // Keep startup and harness diagnostics available after TempDir is gone.
            let mut dirs = vec![self.tmp.path().to_owned()];
            if let Ok(agents) = self.path("home/state/demi/agents").read_dir() {
                dirs.extend(agents.flatten().map(|entry| entry.path()));
            }
            for dir in dirs {
                if let Ok(entries) = dir.read_dir() {
                    for path in entries.flatten().map(|entry| entry.path()) {
                        let startup_log = path.parent() == Some(self.tmp.path());
                        let harness_stderr = path
                            .file_name()
                            .is_some_and(|name| name.to_string_lossy().starts_with("stderr."));
                        if path.extension().is_some_and(|extension| extension == "log")
                            && (startup_log || harness_stderr)
                        {
                            eprintln!(
                                "{}: {}",
                                path.display(),
                                fs::read_to_string(&path).unwrap_or_default()
                            );
                        }
                    }
                }
            }
        }
        if let Some(mut child) = self.daemon.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        if self.probe_daemon_on_drop {
            // Auto-started daemon argv doesn't contain the unique temp path.
            if let Some(pid) = self.daemon_pid() {
                let _ = kill(Pid::from_raw(pid), Signal::SIGKILL);
            }
        }
        // Fixture processes carry this unique path. Never use a broad
        // executable-name match that could kill another World or the owner.
        let _ = Command::new("pkill")
            .args(["-9", "-f"])
            .arg(self.tmp.path().to_string_lossy().chars().fold(
                String::new(),
                |mut pattern, ch| {
                    // pkill takes an extended regular expression, not a literal path.
                    if ".^$[](){}*+?|\\".contains(ch) {
                        pattern.push('\\');
                    }
                    pattern.push(ch);
                    pattern
                },
            ))
            .status();
        if !std::thread::panicking() {
            for entry in self.tmp.path().read_dir().unwrap().flatten() {
                if entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("script-error-")
                {
                    panic!(
                        "unexpected scripted Pi failure: {}",
                        fs::read_to_string(entry.path()).unwrap_or_default()
                    );
                }
            }
        }
    }
}

/// Select one raw record from the scrubbed S3 captures. Ignore capture time.
pub fn pi_capture(capture: &str, direction: &str, matches: impl Fn(&Value) -> bool) -> Value {
    capture
        .lines()
        .find_map(|line| {
            let row: Value = serde_json::from_str(line).unwrap();
            (row["dir"] == direction && matches(&row["rec"])).then(|| row["rec"].clone())
        })
        .expect("Pi capture record not found")
}

/// Static telemetry replies used where a test is not exercising this data.
pub fn pi_telemetry() -> Value {
    pi_model_telemetry("fixture/wire", "minimal")
}

/// As above, but attest the exact model and thinking level chosen by this fake writer.
pub fn pi_model_telemetry(model: &str, thinking: &str) -> Value {
    let (provider, id) = model.split_once('/').unwrap();
    json!([
        {"expect":{"type":"get_state"},"emit":[{"reply":{"success":true,"data":{
            "model":{"provider":provider,"id":id},"thinkingLevel":thinking,
            "sessionFile":"$PI_SESSION_FILE",
            "isStreaming":false,"isCompacting":false,"pendingMessageCount":0
        }}}]},
        {"expect":{"type":"get_commands"},"emit":[{"reply":{"success":true,"data":{"commands":[]}}}]},
        {"expect":{"type":"get_session_stats"},"emit":[{"reply":{"success":true,"data":{}}}]}
    ])
}

/// A fixed input and independent fixed output, represented as Pi wire
/// records. Only tests opt into this exact exchange; the peer never echoes.
pub fn pi_text_exchange(input: &str, output: &str) -> Value {
    json!({
        "expect":{"type":"prompt","message":input,"streamingBehavior":"steer"},
        "emit":[
            {"reply":{"success":true,"data":{"disposition":"started"}}},
            {"record":{"type":"agent_start"}},
            {"record":{"type":"message_end","message":{"role":"user","content":[{"type":"text","text":input}]}}},
            {"record":{"type":"message_start","message":{"role":"assistant"}}},
            {"record":{"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":output}}},
            {"record":{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":output}],"usage":{"input":10,"output":2}}}},
            {"record":{"type":"agent_end","messages":[],"willRetry":false}},
            {"record":{"type":"agent_settled","aborted":false}}
        ]
    })
}

/// The exact continuation expected after a finished launch. The clock comes
/// from the prior launch journal, not a fresh wall-clock sample at resume time.
pub fn pi_resume_text(world: &World, id: &str, launch: u32, reason: &str) -> String {
    let log = fs::read_to_string(world.agent_dir(id).join(format!("events.{launch}.log"))).unwrap();
    let millis = log.lines().last().unwrap().split('\t').nth(2).unwrap();
    let output = world.cmd("python3").args(["-c", "import datetime,sys; print(datetime.datetime.fromtimestamp(int(sys.argv[1]) // 1000, datetime.timezone.utc).strftime('%Y-%m-%d %H:%M UTC'))", millis]).output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let utc = String::from_utf8(output.stdout).unwrap();
    pi_resume_message(reason, utc.trim_end())
}

/// A restored, dormant actor hasn't observed the previous launch's records.
/// It dates the continuation from the durable agent creation time instead.
pub fn restored_resume_text(world: &World, id: &str, reason: &str) -> String {
    let when = sql(
        world,
        &format!(
            "SELECT strftime('%Y-%m-%d %H:%M UTC', created_at / 1000, 'unixepoch') FROM agents WHERE id='{id}'"
        ),
    );
    pi_resume_message(reason, when[0][0].as_str().unwrap())
}

fn pi_resume_message(reason: &str, when: &str) -> String {
    format!(
        "Demi: your previous turn was interrupted ({reason}, {when}); \
this was not a rejection of your last action. Re-check the current state (files, workspace, \
running processes) before repeating any side effect, then continue the task."
    )
}

pub fn wait(predicate: impl FnMut() -> bool) -> bool {
    wait_for(WAIT, predicate)
}

pub fn wait_for(timeout: Duration, predicate: impl FnMut() -> bool) -> bool {
    wait_for_interval(timeout, Duration::from_millis(25), predicate)
}

pub fn wait_for_interval(
    timeout: Duration,
    interval: Duration,
    mut predicate: impl FnMut() -> bool,
) -> bool {
    let end = Instant::now() + timeout;
    while Instant::now() < end {
        if predicate() {
            return true;
        }
        std::thread::sleep(interval);
    }
    predicate()
}

pub fn until(predicate: impl FnMut() -> bool) {
    assert!(wait(predicate), "condition did not become true");
}

pub struct Client {
    // Public within each test crate for tests deliberately exercising raw wire,
    // timeouts and disconnects. Normal calls retain intervening notifications.
    pub r: BufReader<UnixStream>,
    pub w: UnixStream,
    next: u64,
    notes: VecDeque<Value>,
}

impl Client {
    /// Raw transport, deliberately without hello (version/identity tests need it).
    pub fn connect(socket: &Path) -> Self {
        let stream = UnixStream::connect(socket).unwrap();
        stream.set_read_timeout(Some(WAIT)).unwrap();
        Self {
            w: stream.try_clone().unwrap(),
            r: BufReader::new(stream),
            next: 0,
            notes: VecDeque::new(),
        }
    }

    pub fn new(socket: &Path) -> Self {
        let mut client = Self::connect(socket);
        client.ok(
            "hello",
            json!({"client":"cli", "protocolVersion":PROTOCOL_VERSION}),
        );
        client
    }

    pub fn line(&mut self) -> Option<Value> {
        let mut line = String::new();
        match self.r.read_line(&mut line) {
            Ok(0) | Err(_) => None,
            Ok(_) => Some(serde_json::from_str(&line).unwrap()),
        }
    }

    pub fn request(&mut self, method: &str, params: Value) -> Result<Value, Value> {
        self.next += 1;
        let id = self.next;
        writeln!(
            self.w,
            "{}",
            json!({"jsonrpc":"2.0", "id":id, "method":method, "params":params})
        )
        .unwrap();
        loop {
            let value = self.line().expect("response");
            if value["id"] == id {
                return match value.get("error") {
                    Some(error) => Err(error.clone()),
                    None => Ok(value["result"].clone()),
                };
            }
            self.notes.push_back(value);
        }
    }

    pub fn ok(&mut self, method: &str, params: Value) -> Value {
        self.request(method, params)
            .unwrap_or_else(|error| panic!("{method}: {error}"))
    }

    /// `ok`, returning the reply's `id` string.
    pub fn id(&mut self, method: &str, params: Value) -> String {
        self.ok(method, params)["id"].as_str().unwrap().to_owned()
    }

    /// Spawn a worker in `cwd` with a task.
    pub fn spawn(&mut self, cwd: &Path, task: &str) -> String {
        self.id(
            "agents.spawn",
            json!({"role":"worker", "cwd":cwd, "task":task}),
        )
    }

    /// Spawn a named worker in `cwd` with a task.
    pub fn spawn_named(&mut self, cwd: &Path, task: &str, name: &str) -> String {
        self.id(
            "agents.spawn",
            json!({"role":"worker", "cwd":cwd, "task":task, "name":name}),
        )
    }

    /// Spawn a worker in `cwd` with a task and an `env` object.
    pub fn spawn_worker_env(&mut self, cwd: &Path, task: &str, env: Value) -> String {
        self.id(
            "agents.spawn",
            json!({"role":"worker", "cwd":cwd, "task":task, "env":env}),
        )
    }

    pub fn note(&mut self) -> Option<Value> {
        self.notes.pop_front().or_else(|| self.line())
    }

    pub fn get(&mut self, id: &str) -> Value {
        self.ok("agents.get", json!({"id":id}))
    }

    pub fn row(&mut self, id: &str) -> Value {
        self.get(id)["row"].clone()
    }

    pub fn until(&mut self, id: &str, what: &str, predicate: impl Fn(&Value) -> bool) -> Value {
        self.until_for(id, what, WAIT, predicate)
    }

    pub fn until_for(
        &mut self,
        id: &str,
        what: &str,
        timeout: Duration,
        predicate: impl Fn(&Value) -> bool,
    ) -> Value {
        let mut last = Value::Null;
        let hit = wait_for(timeout, || {
            last = self.row(id);
            predicate(&last)
        });
        assert!(hit, "{what}: last row {last}");
        last
    }

    pub fn idle(&mut self, id: &str) -> Value {
        self.until(id, "idle", |row| {
            row["lifecycle"]["state"] == "running" && row["status"] == "idle"
        })
    }

    pub fn transcript(&mut self, id: &str) -> Value {
        self.ok("transcript.get", json!({"id":id}))
    }
}

/// Find the exact headless peer started by this World for one generation.
pub fn pi_pid(world: &World, agent_id: &str, launch: u32) -> i32 {
    let path = world.path(&format!("script-pid-{agent_id}-{launch}"));
    let mut pid = None;
    assert!(
        wait(|| {
            pid = fs::read_to_string(&path)
                .ok()
                .and_then(|text| text.parse::<i32>().ok())
                .filter(|pid| *pid > 1);
            pid.is_some()
        }),
        "missing exact scripted Pi process receipt: {path:?}"
    );
    pid.unwrap()
}

pub fn process_alive(pid: i32) -> bool {
    assert!(pid > 1);
    kill(Pid::from_raw(pid), None).is_ok()
}

pub fn wait_for_child_exit(pid: i32) {
    assert!(
        wait(|| !process_alive(pid)),
        "fixture PID {pid} was not reaped"
    );
}

/// Inspect or mutate only this World's database, committing before returning.
pub fn sql(world: &World, query: &str) -> Value {
    use rusqlite::{Connection, types::ValueRef};
    // Independent connection per observation, never a daemon handle. Walking
    // even a zero-column statement to DONE commits mutations before we return.
    let db = Connection::open_with_flags(
        world.path("home/state/demi/demi.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE,
    )
    .unwrap();
    let mut stmt = db.prepare(query).unwrap();
    let columns = stmt.column_count();
    let mut rows = stmt.query([]).unwrap();
    let mut values = Vec::new();
    while let Some(row) = rows.next().unwrap() {
        let cells = (0..columns)
            .map(|column| match row.get_ref(column).unwrap() {
                ValueRef::Null => Value::Null,
                ValueRef::Integer(n) => n.into(),
                ValueRef::Real(n) => n.into(),
                ValueRef::Text(s) => std::str::from_utf8(s).unwrap().into(),
                ValueRef::Blob(_) => panic!("not a JSON column in {query}"),
            })
            .collect();
        values.push(Value::Array(cells));
    }
    Value::Array(values)
}

/// Ensure the single global director, without seeding a model turn.
pub fn ensure_director(client: &mut Client) -> String {
    let id = client.id("director.ensure", json!({}));
    client.idle(&id);
    id
}
