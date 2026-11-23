//! CLI and TUI attach handoff against the real daemon with fake Pi and zmx.
//! The fake foreground zmx exits immediately to model Ctrl-\\ detaching while
//! leaving its session (and the single-writer lease) alive.

use nix::sys::signal::{Signal, kill};
use nix::unistd::Pid;
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixListener,
    time::{Duration, Instant},
};
mod common;
use common::{BIN, WAIT, World, process_alive, wait, wait_for_interval};

impl World {
    fn new() -> Self {
        let mut world = Self::sandbox();
        fs::create_dir(world.path("work/agent-cwd")).unwrap();
        fs::write(world.path("pi.py"), PI).unwrap();
        fs::write(world.path("zmx.py"), ZMX).unwrap();
        fs::write(world.path("jj.toml"), "").unwrap();
        world.extra_env.extend([
            (
                "DEMI_PI_COMMAND".into(),
                json!(["python3", world.path("pi.py"), BIN]).to_string(),
            ),
            // Spaces/metacharacters must reach zmx as argv, not a shell string.
            (
                "DEMI_ZMX_COMMAND".into(),
                json!([
                    "python3",
                    world.path("zmx.py"),
                    "prefix with spaces",
                    "$(not-a-shell-expansion)"
                ])
                .to_string(),
            ),
            (
                "ZMX_SESSION".into(),
                "ambient-session-must-be-removed".into(),
            ),
            (
                "ZMX_DIR".into(),
                "ambient-zmx-dir-must-be-overridden".into(),
            ),
            ("DEMI_ATTACH_INHERITED".into(), "keep-this-env".into()),
        ]);
        world
    }

    fn idle_polled(&self, name: &str) {
        // This suite also tolerates a row not yet visible, polling every 40 ms.
        let mut last = Value::Null;
        assert!(
            wait_for_interval(WAIT, Duration::from_millis(40), || {
                last = self
                    .rows()
                    .into_iter()
                    .find(|row| row["name"] == name)
                    .unwrap_or(Value::Null);
                last["lifecycle"]["state"] == "running" && last["status"] == "idle"
            }),
            "{name} never became idle: {last}"
        );
    }

    fn host_calls(&self) -> Vec<Value> {
        let path = self.path("home/host-calls.jsonl");
        fs::read_to_string(path)
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    fn pi_argv(&self) -> Vec<Vec<String>> {
        fs::read_to_string(self.path("home/pi-argv.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    fn wait_for_pi_launches(&self, count: usize) -> Vec<Vec<String>> {
        let deadline = Instant::now() + WAIT;
        loop {
            let launches = self.pi_argv();
            if launches.len() >= count {
                return launches;
            }
            assert!(
                Instant::now() < deadline,
                "Pi launch argv log is incomplete: {launches:?}"
            );
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    fn tui_attach(&self, expected_calls: usize) {
        let driver = r#"
import fcntl, json, os, pty, select, signal, struct, sys, termios, time
binary = os.environ['DEMI_BIN']
pid, fd = pty.fork()
if pid == 0:
    os.execve(binary, [binary], os.environ.copy())
fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack('HHHH', 28, 100, 0, 0))
buf = bytearray()
cpr_replied = False
def collect(until, timeout):
    global cpr_replied
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        ready, _, _ = select.select([fd], [], [], 0.08)
        if ready:
            try: data = os.read(fd, 65536)
            except OSError: return False
            if not data: return False
            buf.extend(data)
            if bytes([27]) + b'[6n' in buf and not cpr_replied:
                os.write(fd, bytes([27]) + b'[1;1R')
                cpr_replied = True
            if until in buf: return True
    return False
if not collect(b'w1', 12):
    os.kill(pid, signal.SIGKILL); os.waitpid(pid, 0)
    print('TUI did not render the agent tree', file=sys.stderr); sys.exit(2)
time.sleep(0.12)
os.write(fd, b'j')
time.sleep(0.12)
os.write(fd, b' ')
time.sleep(0.12)
os.write(fd, b'a')
path = os.path.join(os.environ['HOME'], 'host-calls.jsonl')
deadline = time.monotonic() + 12
while time.monotonic() < deadline:
    try:
        with open(path) as f: count = len(f.readlines())
    except FileNotFoundError: count = 0
    if count >= int(os.environ['DEMI_EXPECTED_CALLS']): break
    time.sleep(0.05)
else:
    os.kill(pid, signal.SIGKILL); os.waitpid(pid, 0)
    print('TUI attach callback did not invoke zmx', file=sys.stderr); sys.exit(3)
os.write(fd, b'q')
deadline = time.monotonic() + 8
while time.monotonic() < deadline:
    got, status = os.waitpid(pid, os.WNOHANG)
    if got == pid: break
    collect(b'__never__', 0.1)
else:
    os.kill(pid, signal.SIGKILL); os.waitpid(pid, 0)
    print('TUI did not exit after q', file=sys.stderr); sys.exit(4)
try:
    while True:
        ready, _, _ = select.select([fd], [], [], 0.05)
        if not ready: break
        data = os.read(fd, 65536)
        if not data: break
        buf.extend(data)
except OSError: pass
if not os.WIFEXITED(status) or os.WEXITSTATUS(status) != 0:
    print('TUI exited unsuccessfully: status=%r tail=%r' % (status, bytes(buf[-1000:])), file=sys.stderr); sys.exit(5)
if b'\x1b[?1049l' not in buf:
    print('TUI did not restore the alternate screen', file=sys.stderr); sys.exit(6)
"#;
        let output = self
            .cmd("python3")
            .arg("-c")
            .arg(driver)
            .env("DEMI_BIN", BIN)
            .env("DEMI_EXPECTED_CALLS", expected_calls.to_string())
            .output()
            .expect("python3 with stdlib pty is required for this test");
        assert!(
            output.status.success(),
            "TUI PTY failed: {}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn cli_detach_reattach_and_tui_share_the_same_fenced_handoff() {
    let world = World::new();
    let cwd = world.path("work/agent-cwd");
    world.ok(&[
        "dispatch",
        "--cwd",
        cwd.to_str().unwrap(),
        "--thinking",
        "high",
        "--model",
        "provider/dispatch-model",
        "--tools",
        "+codemode,-write",
        "fake:{\"reply\":\"ready\"}",
    ]);
    world.idle_polled("w1");
    let launches = world.wait_for_pi_launches(1);
    fn option<'a>(args: &'a [String], flag: &str) -> &'a str {
        args.windows(2)
            .find(|pair| pair[0] == flag)
            .map(|pair| pair[1].as_str())
            .unwrap_or_else(|| panic!("missing {flag} in {args:?}"))
    }
    assert_eq!(option(&launches[0], "--model"), "provider/dispatch-model");
    assert_eq!(option(&launches[0], "--thinking"), "high");
    assert_eq!(option(&launches[0], "--tools"), "+codemode,-write");
    // Pi discovers the owner's APPEND_SYSTEM.md itself.
    assert!(
        !launches[0]
            .iter()
            .any(|arg| arg == "--append-system-prompt")
    );

    let first = world.ok(&["attach", "--force", "w1"]);
    assert!(first.contains("lease retained"), "{first}");
    let launches = world.wait_for_pi_launches(2);
    assert_eq!(option(&launches[1], "--model"), "provider/dispatch-model");
    assert_eq!(option(&launches[1], "--thinking"), "high");
    assert_eq!(option(&launches[1], "--tools"), "+codemode,-write");
    assert!(
        !launches[1]
            .iter()
            .any(|arg| arg == "--append-system-prompt")
    );
    let denied = world.demi(&["send", "w1", "must-not-write"]);
    assert!(!denied.status.success());
    assert!(
        String::from_utf8_lossy(&denied.stderr).contains("attach lease owns the session"),
        "{}",
        String::from_utf8_lossy(&denied.stderr)
    );

    let second = world.ok(&["attach", "w1"]);
    assert!(second.contains("lease retained"), "{second}");
    let calls = world.host_calls();
    assert_eq!(calls.len(), 2, "each CLI attach runs one foreground client");
    assert_eq!(calls[0]["argv"], calls[1]["argv"]);
    assert_eq!(calls[0]["argv"][2], "attach");
    assert_eq!(calls[0]["argv"][0], "prefix with spaces");
    assert_eq!(calls[0]["argv"][1], "$(not-a-shell-expansion)");
    assert_eq!(calls[0]["cwd"], json!(cwd));
    assert_eq!(calls[0]["zmxDir"], json!(world.path("rt/zmx")));
    assert_eq!(calls[0]["hadZmxSession"], false);
    assert_eq!(calls[0]["inherited"], "keep-this-env");

    // space-a in the TUI reaches HostAction::Attach while the terminal is
    // suspended. Its zmx call must match the CLI's argv/env/cwd and session.
    world.tui_attach(3);
    let calls = world.host_calls();
    assert_eq!(calls.len(), 3);
    assert_eq!(calls[2]["argv"], calls[0]["argv"]);
    assert_eq!(calls[2]["cwd"], calls[0]["cwd"]);
    assert_eq!(calls[2]["zmxDir"], calls[0]["zmxDir"]);
    assert_eq!(calls[2]["hadZmxSession"], false);
    assert_eq!(calls[2]["inherited"], "keep-this-env");

    // The escape hatch refuses while the interactive Pi holds the session.
    let refused = world.demi(&["attach", "--release", "w1"]);
    assert!(!refused.status.success());
    assert!(
        ["lock", "is live"]
            .iter()
            .any(|s| String::from_utf8_lossy(&refused.stderr).contains(s)),
        "{}",
        String::from_utf8_lossy(&refused.stderr)
    );
    // Quitting Pi returns the agent at once; no "lease retained".
    fs::write(world.path("home/quit-pi"), "").unwrap();
    let quit = world.ok(&["attach", "w1"]);
    assert!(!quit.contains("lease retained"), "{quit}");
    assert!(
        quit.contains("lease returned to Demi") || quit.contains("back under Demi"),
        "{quit}"
    );
    world.idle_polled("w1");
    let none = world.demi(&["attach", "--release", "w1"]);
    assert!(
        String::from_utf8_lossy(&none.stderr).contains("no active attach lease"),
        "{}",
        String::from_utf8_lossy(&none.stderr)
    );
}

#[test]
fn director_exclude_tools_reach_only_the_director_on_launch_and_attach() {
    let world = World::new();
    world.config("[director]\nname = 'Demi'\nexclude_tools = ['subagent', 'other_tool']\n");
    let cwd = world.path("work/agent-cwd");
    world.ok(&[
        "dispatch",
        "--cwd",
        cwd.to_str().unwrap(),
        "fake:{\"reply\":\"ready\"}",
    ]);
    world.idle_polled("w1");
    world.ok(&["director", "new"]);
    world.idle_polled("Demi");
    let launches = world.wait_for_pi_launches(2);
    let exclude = |args: &[String]| {
        args.windows(2)
            .find(|pair| pair[0] == "--exclude-tools")
            .map(|pair| pair[1].clone())
    };
    let worker = launches.iter().find(|args| exclude(args).is_none());
    assert!(
        worker.is_some(),
        "the worker launches without exclusions: {launches:?}"
    );
    let director: Vec<_> = launches.iter().filter_map(|args| exclude(args)).collect();
    assert_eq!(director, ["subagent,other_tool"], "{launches:?}");

    // The interactive (attached) director launch excludes them too.
    let attached = world.ok(&["attach", "Demi"]);
    assert!(attached.contains("lease retained"), "{attached}");
    let launches = world.wait_for_pi_launches(3);
    assert_eq!(
        exclude(&launches[2]).as_deref(),
        Some("subagent,other_tool")
    );
}

#[test]
fn replacing_an_attached_director_is_refused_without_creating_a_second() {
    let world = World::new();
    world.ok(&["director", "new"]);
    world.idle_polled("director");
    let attached = world.ok(&["attach", "director"]);
    assert!(attached.contains("lease retained"), "{attached}");
    assert_eq!(world.rows()[0]["lifecycle"]["state"], "attached");

    let refused = world.demi(&["director", "new"]);
    assert!(!refused.status.success());
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("active attach lease"),
        "{}\n{}",
        String::from_utf8_lossy(&refused.stderr),
        fs::read_to_string(world.path("home/state/demi/demid.log")).unwrap_or_default()
    );
    let rows = world.rows();
    assert_eq!(rows.len(), 1, "refusal leaves no duplicate director");
    assert_eq!(rows[0]["role"], "director");
    assert_eq!(rows[0]["lifecycle"]["state"], "attached");
}

#[test]
fn attach_exec_keeps_the_tty_foreground_and_receipts_terminal_sigint() {
    let world = World::new();
    let child = world.path("interactive.py");
    fs::write(&child, r#"
import os, signal, time
assert all(os.isatty(fd) for fd in (0, 1, 2)), 'terminal stdio must be inherited'
assert os.tcgetpgrp(0) == os.getpgrp() == os.getppid(), 'child must stay in the helper foreground group'
assert signal.getsignal(signal.SIGINT) is signal.default_int_handler, 'ignored SIGINT leaked'
assert signal.getsignal(signal.SIGQUIT) == signal.SIG_DFL
assert signal.getsignal(signal.SIGHUP) == signal.SIG_DFL
signal.signal(signal.SIGINT, signal.SIG_DFL)
print('TTY READY', flush=True)
while True: time.sleep(1)
"#).unwrap();
    let driver = r#"
import json, os, pathlib, pty, select, signal, sys, time
root = pathlib.Path(os.environ['HOME'])
agent = root/'agent'; agent.mkdir()
lock = agent/'shim.lock'
receipt = agent/'attach.lease123.exit'
authority = agent/'attach.lease123.authority'
authority.write_bytes(b'armed\n')
pid, fd = pty.fork()
if pid == 0:
    # The helper must reset the child's signals even when its launcher ignored them.
    for sig in (signal.SIGINT, signal.SIGQUIT, signal.SIGHUP): signal.signal(sig, signal.SIG_IGN)
    binary = os.environ['DEMI_BIN']
    os.execve(binary, [binary, 'attach-exec', '--lock', str(lock), '--exit', str(receipt),
        '--authority', str(authority), '--', sys.executable, os.environ['INTERACTIVE']], os.environ.copy())
buf, reaped = bytearray(), False
try:
    deadline = time.monotonic() + 10
    while b'TTY READY' not in buf and time.monotonic() < deadline:
        if select.select([fd], [], [], .05)[0]:
            try: buf.extend(os.read(fd, 65536))
            except OSError: break
    assert b'TTY READY' in buf, bytes(buf)
    os.write(fd, b'\x03') # terminal ISIG sends SIGINT to the entire foreground group
    while time.monotonic() < deadline:
        got, status = os.waitpid(pid, os.WNOHANG)
        if got:
            reaped = True
            assert os.waitstatus_to_exitcode(status) == 130, status
            break
        time.sleep(.01)
    assert reaped, 'helper did not survive SIGINT to write the receipt'
    assert json.loads(receipt.read_text()) == {'code': None, 'signal': 'SIGINT'}
    assert not pathlib.Path(str(receipt)+'.tmp').exists()
finally:
    if not reaped:
        try: os.killpg(pid, signal.SIGKILL)
        except ProcessLookupError: pass
        os.waitpid(pid, 0)
    os.close(fd)
"#;
    let output = world
        .cmd("python3")
        .args(["-c", driver])
        .env("DEMI_BIN", BIN)
        .env("INTERACTIVE", child)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let agent = world.path("home/agent");
    assert_eq!(
        fs::read_to_string(agent.join("writer.attach-lease123.proof")).unwrap(),
        "attach-lease123 reaped\n"
    );
    let duplicate = world
        .cmd(BIN)
        .args([
            "attach-exec",
            "--lock",
            agent.join("shim.lock").to_str().unwrap(),
            "--exit",
            agent.join("attach.lease123.exit").to_str().unwrap(),
            "--authority",
            agent.join("attach.lease123.authority").to_str().unwrap(),
            "--",
            "true",
        ])
        .output()
        .unwrap();
    assert_eq!(duplicate.status.code(), Some(125));
    assert_eq!(
        fs::read_to_string(agent.join("attach.lease123.exit")).unwrap(),
        "{\"code\":null,\"signal\":\"SIGINT\"}\n"
    );
}

#[test]
fn attach_exec_requires_exact_armed_generation_authority() {
    let world = World::new();
    let agent = world.path("home/authority-agent");
    fs::create_dir_all(&agent).unwrap();
    let lock = agent.join("shim.lock");
    let exit = agent.join("attach.lease123.exit");
    let authority = agent.join("attach.lease123.authority");
    let invoke = || {
        world
            .cmd(BIN)
            .args([
                "attach-exec",
                "--lock",
                lock.to_str().unwrap(),
                "--exit",
                exit.to_str().unwrap(),
                "--authority",
                authority.to_str().unwrap(),
                "--",
                "true",
            ])
            .output()
            .unwrap()
    };

    fs::write(&authority, b"armed").unwrap();
    let refused = invoke();
    assert_eq!(refused.status.code(), Some(125));
    assert!(String::from_utf8_lossy(&refused.stderr).contains("not authorized"));
    assert!(!exit.exists());
    assert!(!agent.join("writer.may-start").exists());

    fs::write(&authority, b"armed\n").unwrap();
    let allowed = invoke();
    assert!(
        allowed.status.success(),
        "{}{}",
        String::from_utf8_lossy(&allowed.stdout),
        String::from_utf8_lossy(&allowed.stderr)
    );
    assert_eq!(
        fs::read_to_string(exit).unwrap(),
        "{\"code\":0,\"signal\":null}\n"
    );
}

#[test]
fn attach_exec_crash_without_generation_proof_refuses_replacement_and_leaves_child_alone() {
    let world = World::new();
    let agent = world.path("home/guarded-agent");
    fs::create_dir_all(&agent).unwrap();
    let lock = agent.join("shim.lock");
    let exit = agent.join("attach.lease123.exit");
    let authority = agent.join("attach.lease123.authority");
    let child_pid = world.path("home/orphan.pid");
    fs::write(&authority, b"armed\n").unwrap();
    let script = "import pathlib,sys,time; pathlib.Path(sys.argv[1]).write_text(str(__import__('os').getpid())); time.sleep(60)";
    let mut helper = world
        .cmd(BIN)
        .args([
            "attach-exec",
            "--lock",
            lock.to_str().unwrap(),
            "--exit",
            exit.to_str().unwrap(),
            "--authority",
            authority.to_str().unwrap(),
            "--",
            "python3",
            "-c",
            script,
            child_pid.to_str().unwrap(),
        ])
        .spawn()
        .unwrap();
    assert!(wait(|| child_pid.is_file()), "attach child never started");
    let pid: i32 = fs::read_to_string(&child_pid).unwrap().parse().unwrap();
    helper.kill().unwrap();
    helper.wait().unwrap();

    let replacement = world
        .cmd(BIN)
        .args([
            "attach-exec",
            "--lock",
            lock.to_str().unwrap(),
            "--exit",
            exit.to_str().unwrap(),
            "--authority",
            authority.to_str().unwrap(),
            "--",
            "true",
        ])
        .output()
        .unwrap();
    assert_eq!(replacement.status.code(), Some(125));
    assert!(
        String::from_utf8_lossy(&replacement.stderr).contains("unresolved writer fence"),
        "{}",
        String::from_utf8_lossy(&replacement.stderr)
    );
    assert!(
        !exit.exists(),
        "missing proof must not be replaced by an exit receipt"
    );
    assert!(
        process_alive(pid),
        "refusing replacement must not kill the old child"
    );
    kill(Pid::from_raw(pid), Signal::SIGKILL).unwrap();
    assert!(wait(|| !process_alive(pid)), "orphaned child did not exit");
}

#[test]
fn cli_notifies_attach_end_after_the_foreground_command_fails() {
    let world = World::socket_only();
    let home = world.path("home");
    let runtime = world.path("runtime");
    let cwd = world.path("agent cwd");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&runtime).unwrap();
    fs::create_dir_all(&cwd).unwrap();
    let listener = UnixListener::bind(runtime.join("demid.sock")).unwrap();
    let expected_cwd = cwd.clone();
    let server = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut writer = stream;
        let mut calls = Vec::new();
        loop {
            let mut line = String::new();
            assert!(reader.read_line(&mut line).unwrap() > 0);
            let request: Value = serde_json::from_str(&line).unwrap();
            calls.push(request.clone());
            let result = match request["method"].as_str().unwrap() {
                "hello" => {
                    json!({"daemonVersion": "fixture", "protocolVersion": demi_protocol::PROTOCOL_VERSION})
                }
                "agents.resolve" => json!({
                    "id":"01ARZ3NDEKTSV4RRFFQ69G5FAV",
                    "name":"w1",
                    "role":"worker",
                    "depth":0,
                    "harness":"pi",
                    "cwd":expected_cwd,
                    "lifecycle":{"state":"running"},
                    "status":"idle",
                    "openRequests":0
                }),
                "attach.begin" => json!({
                    "leaseId":"lease-after-command-failure",
                    "argv":["python3","-c",concat!(
                        "import json,os,pathlib,sys; ",
                        "pathlib.Path('command-result.json').write_text(json.dumps({",
                        "'argv':sys.argv,'cwd':os.getcwd(),",
                        "'configured':os.getenv('ATTACH_VALUE'),",
                        "'inherited':os.getenv('CARRY'),",
                        "'zmxDir':os.getenv('ZMX_DIR'),",
                        "'hasZmxSession':'ZMX_SESSION' in os.environ})); ",
                        "sys.exit(7)"
                    )],
                    "cwd":expected_cwd,
                    "env":{"ATTACH_VALUE":"from-attach-result","ZMX_DIR":"configured-zmx"},
                    "unsetEnv":["ZMX_SESSION"],
                    "zmxSession":"demi-w1-lease-after-command-failure"
                }),
                "attach.end" => json!({
                    "leaseId":"lease-after-command-failure",
                    "state":"attached",
                    "zmxSession":"demi-w1-lease-after-command-failure",
                    "startedAt":1
                }),
                method => panic!("unexpected RPC {method}"),
            };
            writeln!(
                writer,
                "{}",
                json!({
                    "jsonrpc":"2.0",
                    "id":request["id"],
                    "result":result
                })
            )
            .unwrap();
            if request["method"] == "attach.end" {
                return calls;
            }
        }
    });

    let result_file = cwd.join("command-result.json");
    let output = world
        .cmd(BIN)
        .args(["attach", "--force", "w1"])
        .env("HOME", &home)
        .env("DEMI_RUNTIME_DIR", &runtime)
        .env("CARRY", "inherited-value")
        .env("ZMX_SESSION", "must-be-unset")
        .current_dir(&cwd)
        .output()
        .unwrap();
    assert!(!output.status.success(), "foreground process exits 7");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("exited with exit status: 7"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("lease retained"));
    let executed: Value = serde_json::from_slice(&fs::read(result_file).unwrap()).unwrap();
    assert_eq!(executed["cwd"], json!(cwd));
    assert_eq!(executed["configured"], "from-attach-result");
    assert_eq!(executed["inherited"], "inherited-value");
    assert_eq!(executed["zmxDir"], "configured-zmx");
    assert_eq!(executed["hasZmxSession"], false);

    let calls = server.join().unwrap();
    assert_eq!(
        calls
            .iter()
            .map(|c| c["method"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["hello", "agents.resolve", "attach.begin", "attach.end"]
    );
    assert_eq!(calls[2]["params"]["force"], true);
    assert_eq!(calls[3]["params"]["leaseId"], "lease-after-command-failure");
}

#[test]
fn ctrl_c_on_a_waiting_cli_attach_cancels_the_pending_handoff() {
    let world = World::new();
    let slow = format!(
        "fake:{}",
        json!({"reply": "a b c d e f g h", "chunks": 8, "delay_ms": 400})
    );
    world.ok(&["dispatch", &slow]);
    let deadline = Instant::now() + WAIT;
    while world.rows()[0]["status"] != "thinking" {
        assert!(Instant::now() < deadline, "w1 never started thinking");
        std::thread::sleep(Duration::from_millis(40));
    }

    let mut waiting = world
        .cmd(BIN)
        .args(["attach", "w1"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    // The CLI says at once why it is waiting and how to get out.
    let mut stderr = BufReader::new(waiting.stderr.take().unwrap());
    let mut line = String::new();
    stderr.read_line(&mut line).unwrap();
    assert!(
        line.contains("waiting for w1's turn to finish")
            && line.contains("Ctrl+C to cancel")
            && line.contains("--force"),
        "{line}"
    );
    // Once its begin is in, a second attach names the CLI command that
    // cancels the first.
    wait_releasing(&world);
    let again = world.demi(&["attach", "w1"]);
    let again = String::from_utf8_lossy(&again.stderr);
    assert!(
        again.contains("already waiting") && again.contains("`demi attach --release w1`"),
        "{again}"
    );
    // That attach does not wait, so it does not say it does.
    assert!(!again.contains("before attaching"), "{again}");

    kill(Pid::from_raw(waiting.id() as i32), Signal::SIGINT).unwrap();
    let status = waiting.wait().unwrap();
    let mut rest = String::new();
    std::io::Read::read_to_string(&mut stderr, &mut rest).unwrap();
    assert!(!status.success());
    assert!(
        rest.contains("attach cancelled; w1 is running under Demi"),
        "{rest}"
    );

    // The turn finishes under Demi; no zmx session or client ever starts.
    world.idle_polled("w1");
    assert!(world.host_calls().is_empty());
    assert_eq!(
        fs::read_dir(world.path("rt/zmx"))
            .map(|d| d.count())
            .unwrap_or(0),
        0
    );
    world.ok(&["send", "w1", "fake:{\"reply\":\"still mine\"}"]);
    world.idle_polled("w1");
    assert!(world.ok(&["show", "w1"]).contains("still mine"));
}

#[test]
fn hangup_during_the_wait_cancels_the_pending_handoff() {
    let world = World::new();
    let slow = format!(
        "fake:{}",
        json!({"reply": "a b c d e f", "chunks": 6, "delay_ms": 300})
    );
    world.ok(&["dispatch", &slow]);
    let deadline = Instant::now() + WAIT;
    while world.rows()[0]["status"] != "thinking" {
        assert!(Instant::now() < deadline, "w1 never started thinking");
        std::thread::sleep(Duration::from_millis(40));
    }
    let waiting = world
        .cmd(BIN)
        .args(["attach", "w1"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    // The owner closes the window once the attach is pending.
    wait_releasing(&world);
    kill(Pid::from_raw(waiting.id() as i32), Signal::SIGHUP).unwrap();
    let out = waiting.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("attach cancelled; w1 is running under Demi"),
        "{stderr}"
    );
    world.idle_polled("w1");
    assert!(world.host_calls().is_empty());
}

/// Waits, without competing for the lease, until `w1`'s attach is pending.
fn wait_releasing(world: &World) {
    let id = world.rows()[0]["id"].clone();
    assert!(
        wait_for_interval(WAIT, Duration::from_millis(10), || {
            world.client().ok("attach.status", json!({"id":id}))["state"] == "releasing"
        }),
        "the attach never began"
    );
}

fn wait_for_file(path: &std::path::Path) {
    assert!(
        wait_for_interval(WAIT, Duration::from_millis(10), || path.exists()),
        "{} never appeared",
        path.display()
    );
}

#[test]
fn ctrl_c_too_late_to_cancel_attaches_instead_of_hiding_pi() {
    let world = World::new();
    world.ok(&["dispatch", "fake:{\"reply\":\"ready\"}"]);
    world.idle_polled("w1");
    let id = world.rows()[0]["id"].as_str().unwrap().to_owned();
    // The RPC harness lingers after stdin closes, widening the window
    // between the turn settling and the zmx session existing.
    fs::write(world.path("home/pi-slow-exit"), "").unwrap();
    let attach = world
        .cmd(BIN)
        .args(["attach", "w1"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    wait_for_file(&world.path(&format!("home/stdin-closed-{id}")));
    kill(Pid::from_raw(attach.id() as i32), Signal::SIGINT).unwrap();
    let out = attach.wait_with_output().unwrap();
    let (stdout, stderr) = (
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    assert!(out.status.success(), "{stdout}{stderr}");
    assert!(
        stderr.contains("too late to cancel; attaching now"),
        "{stderr}"
    );
    // The owner was attached: the client ran and attach.end reported.
    assert_eq!(world.host_calls().len(), 1);
    assert!(stdout.contains("lease retained"), "{stdout}");
}

#[test]
fn ctrl_c_before_the_zmx_client_takes_the_terminal_still_ends_the_attach() {
    let world = World::new();
    world.ok(&["dispatch", "fake:{\"reply\":\"ready\"}"]);
    world.idle_polled("w1");
    fs::write(world.path("home/zmx-slow-client"), "").unwrap();
    let attach = {
        use std::os::unix::process::CommandExt;
        world
            .cmd(BIN)
            .args(["attach", "w1"])
            .process_group(0)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap()
    };
    wait_for_file(&world.path("home/client-started"));
    // A terminal Ctrl+C reaches the whole foreground group.
    nix::sys::signal::killpg(Pid::from_raw(attach.id() as i32), Signal::SIGINT).unwrap();
    let out = attach.wait_with_output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    // The client died, but the CLI survived to call attach.end and say how
    // to reconnect.
    assert!(!out.status.success());
    assert!(
        stdout.contains("lease retained") && stdout.contains("to reconnect"),
        "{stdout}{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

const PI: &str = r#"
import sys,os,json,subprocess,threading,time,pathlib,fcntl
args=sys.argv[2:]; home=pathlib.Path(os.environ['HOME']); ident=os.environ['DEMI_AGENT_ID']
with open(home/'pi-argv.jsonl','a') as f: f.write(json.dumps(args)+'\n')
extension=args[args.index('--extension')+1]; assert pathlib.Path(extension).is_file()
if '--mode' in args:
    child=subprocess.Popen([sys.argv[1],'fake-pi']+args,stdin=subprocess.PIPE,stdout=subprocess.PIPE,text=True)
    lock=threading.Lock()
    def emit(s):
        with lock: sys.stdout.write(s); sys.stdout.flush()
    def pump():
        for line in child.stdout: emit(line)
    thread=threading.Thread(target=pump); thread.start()
    for line in sys.stdin:
        r=json.loads(line)
        child.stdin.write(line); child.stdin.flush()
    child.stdin.close(); child.wait(); thread.join()
    (home/('stdin-closed-'+ident)).touch()
    if (home/'pi-slow-exit').exists(): time.sleep(2.5)
else:
    assert 'ZMX_SESSION' not in os.environ
    assert 'DEMI_HEADLESS' not in os.environ
    with open(home/'state/demi/agents'/ident/'shim.lock','a') as f:
        try: fcntl.flock(f,fcntl.LOCK_EX|fcntl.LOCK_NB); sys.exit('demi attach-exec must hold shim.lock')
        except BlockingIOError: pass
    while not (home/('finish-'+ident)).exists(): time.sleep(.025)
"#;

const ZMX: &str = r#"
import sys,os,json,pathlib,subprocess,time
home=pathlib.Path(os.environ['HOME'])
assert 'ZMX_SESSION' not in os.environ
if sys.argv[1]=='__watch':
    name=sys.argv[2]; root=pathlib.Path(os.environ['ZMX_DIR']); child=subprocess.Popen(sys.argv[3:])
    (root/(name+'.json')).write_text(json.dumps({'name':name,'pid':os.getpid(),'child':child.pid}))
    child.wait(); (root/(name+'.json')).unlink(missing_ok=True); sys.exit(child.returncode)
assert sys.argv[1:3]==['prefix with spaces','$(not-a-shell-expansion)'], sys.argv
args=sys.argv[3:]
root=pathlib.Path(os.environ['ZMX_DIR']); root.mkdir(parents=True,exist_ok=True)
assert root.name=='zmx'
if args[0]=='list':
    for p in root.glob('*.json'):
        r=json.loads(p.read_text()); print('name='+r['name']+' pid='+str(r['pid'])+' clients=0')
elif args[0]=='attach' and '--labels' in args:
    assert args[2].startswith('demi_agent=')
    db=__import__('sqlite3').connect(home/'state/demi/demi.db')
    payload=json.loads(db.execute('SELECT payload FROM attach_leases ORDER BY rowid DESC LIMIT 1').fetchone()[0])
    assert payload['status']['state']=='attached', 'lease intent must exist before zmx create'
    db.close()
    name=args[3]
    subprocess.Popen([sys.executable,__file__,'__watch',name]+args[4:],stdin=subprocess.DEVNULL,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL,start_new_session=True)
    for _ in range(500):
        if (root/(name+'.json')).exists(): break
        time.sleep(.01)
    else: sys.exit(5)
elif args[0]=='attach':
    if (home/'zmx-slow-client').exists():
        (home/'client-started').touch(); time.sleep(3)
    with open(home/'host-calls.jsonl','a') as f:
        f.write(json.dumps({'argv':sys.argv[1:],'cwd':os.getcwd(),'zmxDir':os.environ.get('ZMX_DIR'),
            'hadZmxSession':'ZMX_SESSION' in os.environ,'inherited':os.environ.get('DEMI_ATTACH_INHERITED')})+'\n')
    if (home/'quit-pi').exists():
        # The owner quits Pi: the session ends before the client returns.
        name=args[1]; (home/('finish-'+name.split('-')[1])).touch()
        while (root/(name+'.json')).exists(): time.sleep(.025)
    sys.exit(0) # Ctrl-\\: client returns, zmx session stays alive
else: sys.exit(2)
"#;
