//! PTY smoke test for the real `demi` TUI over demid and demi-fake.
//! Uses Python's standard-library pty module, so the test adds no PTY crate or
//! network requirement.

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::time::{Duration, Instant};

use nix::sys::signal::{Signal, kill};
use nix::unistd::Pid;
use serde_json::Value;
use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_demi-it");
const WAIT: Duration = Duration::from_secs(15);

struct World {
    tmp: TempDir,
}

impl World {
    fn new() -> World {
        let tmp = tempfile::tempdir().unwrap();
        for d in ["home", "work"] {
            fs::create_dir(tmp.path().join(d)).unwrap();
        }
        fs::write(
            tmp.path().join("jj.toml"),
            "[user]\nname = \"TUI test\"\nemail = \"tui@example.invalid\"\n\n[snapshot]\nauto-update-stale = false\n",
        )
        .unwrap();
        World { tmp }
    }

    fn path(&self, p: &str) -> PathBuf {
        self.tmp.path().join(p)
    }

    fn cmd(&self, program: &str) -> Command {
        let home = self.path("home");
        let mut c = Command::new(program);
        c.env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", &home)
            .env("XDG_STATE_HOME", home.join("state"))
            .env("XDG_DATA_HOME", home.join("data"))
            .env("XDG_CONFIG_HOME", home.join("config"))
            .env("DEMI_RUNTIME_DIR", self.path("rt"))
            .env(
                "DEMI_PI_COMMAND",
                serde_json::json!([BIN, "fake-pi"]).to_string(),
            )
            .env("JJ_CONFIG", self.path("jj.toml"))
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("TERM", "xterm-256color")
            .current_dir(self.path("work"));
        c
    }

    fn demi(&self, args: &[&str]) -> Output {
        self.cmd(BIN).args(args).output().unwrap()
    }

    fn jj(&self, cwd: &std::path::Path, args: &[&str]) -> String {
        let out = self.cmd("jj").current_dir(cwd).args(args).output().unwrap();
        assert!(
            out.status.success(),
            "jj {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }

    fn ok(&self, args: &[&str]) -> String {
        let out = self.demi(args);
        assert!(
            out.status.success(),
            "demi {args:?}: {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }

    fn rows(&self) -> Vec<Value> {
        serde_json::from_str(&self.ok(&["ls", "--json"])).unwrap()
    }

    fn daemon_pid(&self) -> Option<i32> {
        let output = self.demi(&["daemon", "status"]);
        String::from_utf8_lossy(&output.stdout)
            .split("pid ")
            .nth(1)?
            .split(',')
            .next()?
            .parse()
            .ok()
    }
}

impl Drop for World {
    fn drop(&mut self) {
        if let Some(pid) = self.daemon_pid() {
            let _ = kill(Pid::from_raw(pid), Signal::SIGKILL);
        }
        let _ = Command::new("pkill")
            .args(["-9", "-f"])
            .arg(self.tmp.path())
            .status();
    }
}

#[test]
fn tui_sends_from_editor_and_restores_the_terminal() {
    let world = World::new();
    let repo = world.path("work/repo");
    let init = world
        .cmd("jj")
        .args(["git", "init", "--colocate", repo.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        init.status.success(),
        "jj init: {}",
        String::from_utf8_lossy(&init.stderr)
    );
    fs::write(repo.join("a.txt"), "base contents\n").unwrap();
    world.jj(&repo, &["commit", "-m", "base"]);
    world.jj(&repo, &["bookmark", "create", "main", "-r", "@-"]);

    let task = format!(
        "fake:{}",
        serde_json::json!({
            "tools": [{"name":"ask_user_question", "args":{}, "result":"answered", "ask":{
                "method":"select", "title":"Pick a colour", "options":["red", "blue"]
            }}],
            "reply":"thanks"
        })
    );
    world.ok(&[
        "dispatch",
        "--cwd",
        repo.to_str().unwrap(),
        "--isolated",
        "--base",
        "main",
        &task,
    ]);
    let end = Instant::now() + WAIT;
    loop {
        let rows = world.rows();
        if rows
            .iter()
            .any(|r| r["name"] == "w1" && r["openRequests"] == 1)
        {
            break;
        }
        assert!(Instant::now() < end, "fake agent question did not open");
        std::thread::sleep(Duration::from_millis(40));
    }
    let workspace = PathBuf::from(world.rows()[0]["cwd"].as_str().unwrap());
    assert!(
        workspace.starts_with(world.path("home/data/demi/workspaces")),
        "expected isolated workspace, got {workspace:?}"
    );
    let jj_before = world.jj(&workspace, &["status"]);
    assert!(
        jj_before.contains("no changes"),
        "unexpected baseline: {jj_before}"
    );

    let driver = r#"
import fcntl, os, pty, select, signal, struct, sys, termios, time
binary = os.environ['DEMI_BIN']
pid, fd = pty.fork()
if pid == 0:
    os.execve(binary, [binary], os.environ.copy())
fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack('HHHH', 28, 100, 0, 0))
buf = bytearray()
def collect(until, timeout):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        ready, _, _ = select.select([fd], [], [], 0.08)
        if ready:
            try:
                data = os.read(fd, 65536)
            except OSError:
                return False
            if not data:
                return False
            buf.extend(data)
            if until in buf:
                return True
    return False
if not collect(b'w1', 12):
    os.kill(pid, signal.SIGKILL)
    os.waitpid(pid, 0)
    print('TUI did not render the agent tree', file=sys.stderr)
    sys.exit(2)
time.sleep(0.15)
# Open the inbox and accept the first single-select option.
os.write(fd, b'r\r')
time.sleep(0.45)
os.write(fd, b'\x1b')
time.sleep(0.12)
os.write(fd, b'\t\tmessage from pty\r')
# Give the local daemon request time to land before leaving the UI.
collect(b'message from pty', 3)
os.write(fd, b'\x1b')
time.sleep(0.12)
os.write(fd, b'\x1b')
time.sleep(0.12)
os.write(fd, b'q')
deadline = time.monotonic() + 8
status = None
done = False
while time.monotonic() < deadline:
    got, status = os.waitpid(pid, os.WNOHANG)
    if got == pid:
        done = True
        break
    collect(b'__never__', 0.1)
if not done:
    os.kill(pid, signal.SIGKILL)
    os.waitpid(pid, 0)
    print('TUI did not exit after q')
    sys.exit(3)
# Flush bytes written during shutdown.
try:
    while True:
        ready, _, _ = select.select([fd], [], [], 0.05)
        if not ready: break
        data = os.read(fd, 65536)
        if not data: break
        buf.extend(data)
except OSError:
    pass
sys.stdout.buffer.write(buf)
if status is None or not os.WIFEXITED(status) or os.WEXITSTATUS(status) != 0:
    print('TUI exited unsuccessfully', file=sys.stderr)
    sys.exit(4)
if b'\x1b[?1049l' not in buf:
    print('alternate screen was not restored', file=sys.stderr)
    sys.exit(5)
"#;
    let out = world
        .cmd("python3")
        .current_dir(&workspace)
        .arg("-c")
        .arg(driver)
        .env("DEMI_BIN", BIN)
        .output()
        .expect("python3 with stdlib pty is required for this test");
    assert!(
        out.status.success(),
        "PTY driver failed: {}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("w1"),
        "tree wasn't rendered"
    );

    let end = Instant::now() + WAIT;
    let mut show = String::new();
    while Instant::now() < end {
        show = world.ok(&["show", "w1"]);
        if show.contains("ok: message from pty") && show.contains("thanks") {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        show.contains("> message from pty")
            && show.contains("ok: message from pty")
            && show.contains("thanks"),
        "TUI input didn't reach the fake harness: {show}"
    );
    assert_eq!(world.jj(&workspace, &["status"]), jj_before);
    assert_eq!(
        fs::read_to_string(workspace.join("a.txt")).unwrap(),
        "base contents\n"
    );
}
