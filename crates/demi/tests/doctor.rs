use std::ffi::OsString;
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use demi_protocol::PROTOCOL_VERSION;
use demi_protocol::daemon::{RpcError, method};
use nix::pty::openpty;
use serde_json::{Value, json};
use tempfile::TempDir;

struct World(TempDir);

impl World {
    fn new() -> Self {
        // Keep the socket path short on both Unix platforms.
        let world = Self(
            tempfile::Builder::new()
                .prefix("doctor-")
                .tempdir_in("/tmp")
                .unwrap(),
        );
        for dir in ["home", "bin", "work"] {
            fs::create_dir(world.path(dir)).unwrap();
        }
        world
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.0.path().join(rel)
    }

    fn cmd(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_demi"));
        cmd.env_clear()
            .current_dir(self.path("work"))
            .env("HOME", self.path("home"))
            .env("PATH", self.path("bin"))
            .env("XDG_CONFIG_HOME", self.path("cfg"))
            .env("XDG_CACHE_HOME", self.path("cache"))
            .env("XDG_STATE_HOME", self.path("state"))
            .env("XDG_DATA_HOME", self.path("data"))
            .env("XDG_RUNTIME_DIR", self.path("xdg-rt"))
            .env("DEMI_RUNTIME_DIR", self.path("selected-rt"))
            .args(["repair", "doctor"]);
        cmd
    }

    fn config(&self, text: &str) -> PathBuf {
        let config = self.path("cfg/demi/config.toml");
        fs::create_dir_all(config.parent().unwrap()).unwrap();
        fs::write(&config, text).unwrap();
        config
    }

    fn helper(&self, rel: &str, mode: u32) -> PathBuf {
        let prog = self.path(rel);
        fs::create_dir_all(prog.parent().unwrap()).unwrap();
        fs::write(&prog, "#!/bin/sh\nprintf ran >> ./wrapper-ran\n").unwrap();
        fs::set_permissions(&prog, fs::Permissions::from_mode(mode)).unwrap();
        prog
    }

    fn listen(&self) -> UnixListener {
        fs::create_dir_all(self.path("selected-rt")).unwrap();
        UnixListener::bind(self.path("selected-rt/demid.sock")).unwrap()
    }
}

fn stdout(output: Output) -> String {
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    String::from_utf8(output.stdout).unwrap()
}

fn row(report: &str, label: &str, expected: &str) {
    assert!(
        report
            .lines()
            .any(|line| line.trim_start().strip_prefix(label).map(str::trim) == Some(expected)),
        "expected {label} {expected}\n{report}"
    );
}

#[test]
fn offline_report_uses_caller_paths_and_creates_nothing() {
    let world = World::new();
    let report = stdout(world.cmd().output().unwrap());
    assert!(report.starts_with(&format!("Demi {}\n", env!("CARGO_PKG_VERSION"))));
    for (label, rel) in [
        ("Config:", "cfg/demi/config.toml"),
        ("SQLite:", "state/demi/demi.db"),
        ("State root:", "state/demi"),
        ("Data root:", "data/demi"),
        ("Cache root:", "cache/demi"),
        ("Workspaces:", "data/demi/workspaces"),
        ("Daemon log:", "state/demi/demid.log"),
        ("Runtime:", "selected-rt"),
        ("Daemon socket:", "selected-rt/demid.sock"),
    ] {
        row(&report, label, &format!("{:?}", world.path(rel)));
    }
    for (label, expected) in [
        ("Pi (core):", "missing"),
        ("jj (workspaces):", "missing"),
        ("zmx (attach):", "missing"),
        ("curl (ntfy):", "not configured"),
        ("Viewer (review):", "not configured"),
        (
            "Terminal:",
            "skipped (requires one foreground tty for input and output)",
        ),
        ("Daemon:", "not running (no socket at this location)"),
    ] {
        row(&report, label, expected);
    }
    for code in [
        "Clipboard 5522:",
        "Drops 72:",
        "Desktop 99:",
        "Status 7501:",
    ] {
        assert!(!report.contains(code), "{report}");
    }
    let mut entries: Vec<_> = fs::read_dir(world.0.path())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    entries.sort_unstable();
    assert_eq!(entries, ["bin", "home", "work"]);
    assert!(fs::read_dir(world.path("home")).unwrap().next().is_none());
}

#[test]
fn resolves_overrides_and_optional_programs_without_running_or_echoing_them() {
    let world = World::new();
    let config_text = "[notify.ntfy]\nserver_url = 'https://private.example'\ntopic = 'private-topic'\n\
                       [review]\ncommand = ['./viewer', 'private-review-arg']\n";
    let config = world.config(config_text);
    let pi = world.helper("bin/private-pi-name", 0o700);
    world.helper("bin/jj", 0o600);
    world.helper("work/other-bin/jj", 0o700);
    world.helper("work/curl", 0o700);
    world.helper("work/viewer", 0o700);
    world.helper("work/no-exec-zmx", 0o600);
    fs::create_dir(world.path("work/.jj")).unwrap();

    let db = world.path("state/demi/demi.db");
    fs::create_dir_all(db.parent().unwrap()).unwrap();
    fs::write(&db, "not SQLite").unwrap();
    let workspace = world.path("data/demi/workspaces/test-workspace");
    fs::create_dir_all(&workspace).unwrap();
    fs::write(workspace.join("sentinel"), "unmodified").unwrap();

    let report = stdout(
        world
            .cmd()
            // Relative directory and an empty element (the working directory).
            .env("PATH", "../bin:other-bin:")
            .env("DEMI_PI_COMMAND", json!([pi, "private-token"]).to_string())
            .env("DEMI_ZMX_COMMAND", r#"["./no-exec-zmx"]"#)
            .output()
            .unwrap(),
    );
    row(&report, "Pi (core):", "available");
    row(&report, "jj (workspaces):", "available");
    row(
        &report,
        "zmx (attach):",
        "missing (not executable or inaccessible)",
    );
    row(&report, "curl (ntfy):", "available");
    row(&report, "Viewer (review):", "available");
    assert!(!report.contains("private-"), "{report}");
    assert!(!report.contains("private.example"), "{report}");
    assert!(!world.path("work/wrapper-ran").exists());
    assert!(!world.path("selected-rt").exists());
    assert_eq!(fs::read_to_string(config).unwrap(), config_text);
    assert_eq!(fs::read_to_string(&db).unwrap(), "not SQLite");
    assert_eq!(
        fs::read_to_string(workspace.join("sentinel")).unwrap(),
        "unmodified"
    );
    assert_eq!(fs::read_dir(db.parent().unwrap()).unwrap().count(), 1);
}

#[test]
fn malformed_commands_and_config_are_findings_without_values() {
    let world = World::new();
    world.helper("bin/pi", 0o700);
    world.helper("bin/zmx", 0o700);
    fs::create_dir(world.path("bin/jj")).unwrap();
    world.config(
        "[notify.ntfy]\nserver_url = 500\ntopic = 'secret-topic'\n[review]\ncommand = []\n",
    );
    let invalid = OsString::from_vec(vec![0xff]);
    for pi in [
        OsString::from("secret-broken-json"),
        OsString::from("[]"),
        OsString::from(r#"["\u0000"]"#),
        invalid,
    ] {
        let report = stdout(
            world
                .cmd()
                .env("DEMI_PI_COMMAND", pi)
                .env("DEMI_ZMX_COMMAND", r#"[" "]"#)
                .output()
                .unwrap(),
        );
        row(&report, "Pi (core):", "invalid command override");
        row(&report, "zmx (attach):", "invalid command override");
        row(
            &report,
            "jj (workspaces):",
            "missing (not executable or inaccessible)",
        );
        row(&report, "curl (ntfy):", "invalid or unreadable config");
        row(&report, "Viewer (review):", "invalid or unreadable config");
        assert!(!report.contains("secret-"), "{report}");
    }
    assert!(!world.path("work/wrapper-ran").exists());

    world.config(
        "[notify.ntfy]\nserver_url = 'https://private.example'\ntopic = 'a-valid-topic'\n\
         [review]\ncommand = ['viewer-not-installed']\n\
         [limits]\nmax_running = 'invalid-but-unrelated'\n",
    );
    let report = stdout(
        world
            .cmd()
            .env("DEMI_PI_COMMAND", r#"["./pi-not-installed"]"#)
            .output()
            .unwrap(),
    );
    row(&report, "Pi (core):", "missing");
    row(&report, "curl (ntfy):", "missing");
    row(&report, "Viewer (review):", "missing");

    let report = stdout(world.cmd().env_remove("PATH").output().unwrap());
    row(&report, "Pi (core):", "not checked (PATH unset)");
    row(&report, "curl (ntfy):", "not checked (PATH unset)");
}

fn read_hello(listener: &UnixListener) -> io::Result<(BufReader<UnixStream>, Value)> {
    listener.set_nonblocking(true)?;
    let deadline = Instant::now() + Duration::from_secs(3);
    let (stream, _) = loop {
        match listener.accept() {
            Ok(pair) => break pair,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(e) => return Err(e),
        }
    };
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(Duration::from_millis(1800)))?;
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let request: Value = serde_json::from_str(&line)?;
    assert_eq!(request["method"], method::HELLO);
    assert_eq!(request["params"]["client"], "cli");
    assert_eq!(request["params"]["protocolVersion"], PROTOCOL_VERSION);
    assert!(request["params"]["agentId"].is_null());
    assert!(request["params"]["desktopEnvironment"].is_null());
    Ok((reader, request))
}

fn respond(listener: UnixListener, payload: Value) {
    let (mut reader, request) = read_hello(&listener).expect("doctor hello");
    let mut response = payload;
    response
        .as_object_mut()
        .unwrap()
        .entry("jsonrpc")
        .or_insert(json!("2.0"));
    response
        .as_object_mut()
        .unwrap()
        .entry("id")
        .or_insert_with(|| request["id"].clone());
    writeln!(reader.get_mut(), "{response}").unwrap();
    // No status, list, presence, shutdown or other RPCs, even after hello succeeds.
    assert_eq!(reader.read_line(&mut String::new()).unwrap(), 0);
}

#[test]
fn sends_only_anonymous_hello_and_reports_compatible_and_incompatible_daemons() {
    for (payload, status) in [
        (
            json!({"result": {"daemonVersion": "private-peer-text", "protocolVersion": PROTOCOL_VERSION}}),
            "running (compatible hello)",
        ),
        (
            json!({"error": {"code": RpcError::VERSION, "message": "private-peer-text"}}),
            "incompatible (hello protocol mismatch)",
        ),
        (
            json!({"result": {"daemonVersion": "private-peer-text", "protocolVersion": PROTOCOL_VERSION + 1}}),
            "incompatible (hello protocol mismatch)",
        ),
        (
            json!({"error": {"code": RpcError::REFUSED, "message": "private-peer-text"}}),
            "unreachable (no valid hello reply)",
        ),
        (
            json!({"jsonrpc": "1.0", "result": {"daemonVersion": "private-peer-text", "protocolVersion": PROTOCOL_VERSION}}),
            "unreachable (no valid hello reply)",
        ),
        (
            json!({"id": 23, "result": {"daemonVersion": "private-peer-text", "protocolVersion": PROTOCOL_VERSION}}),
            "unreachable (no valid hello reply)",
        ),
    ] {
        let world = World::new();
        let server = world.listen();
        let probe = std::thread::spawn(move || respond(server, payload));
        let report = stdout(
            world
                .cmd()
                .env("DEMI_SOCKET", world.path("selected-rt/demid.sock"))
                .env("DEMI_AGENT_ID", "private-agent-id")
                .output()
                .unwrap(),
        );
        probe.join().unwrap();
        row(&report, "Daemon:", status);
        assert!(!report.contains("private-"), "{report}");
        assert!(!world.path("state").exists());
        assert_eq!(fs::read_dir(world.path("selected-rt")).unwrap().count(), 1);
    }
}

#[test]
fn stale_or_unresponsive_local_socket_is_unreachable() {
    let world = World::new();
    let listener = world.listen();
    let mut child = world
        .cmd()
        .env("DEMI_RPC_TIMEOUT_MS", "5000")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // The silent peer must see EOF within its read timeout (1.8s); the probe
    // uses its own deadline, not the 5s RPC override or a subprocess startup budget.
    let result =
        read_hello(&listener).and_then(|(mut reader, _)| reader.read_line(&mut String::new()));
    if !matches!(result, Ok(0)) {
        let _ = child.kill();
    }
    let output = child.wait_with_output().unwrap();
    assert!(matches!(result, Ok(0)), "expected probe EOF: {result:?}");
    row(
        &stdout(output),
        "Daemon:",
        "unreachable (no valid hello reply)",
    );
    drop(listener);
    let report = stdout(world.cmd().output().unwrap());
    row(&report, "Daemon:", "unreachable (no valid hello reply)");
    assert!(Path::exists(&world.path("selected-rt/demid.sock")));
    assert!(!world.path("state").exists());
}

fn pty_stdout(mut cmd: Command) -> Vec<u8> {
    let pty = openpty(None, None).unwrap();
    let mut master = fs::File::from(pty.master);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::from(pty.slave))
        .stderr(Stdio::piped());
    let child = cmd.spawn().unwrap();
    drop(cmd);
    let mut bytes = Vec::new();
    let mut buffer = [0; 4096];
    loop {
        match master.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => bytes.extend_from_slice(&buffer[..count]),
            // Linux reports EIO after the last slave descriptor closes; macOS returns EOF.
            Err(error) if error.raw_os_error() == Some(nix::errno::Errno::EIO as i32) => {
                break;
            }
            Err(error) => panic!("read PTY: {error}"),
        }
    }
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    bytes
}

fn strip_sgr(bytes: &[u8]) -> Vec<u8> {
    let mut stripped = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i..].starts_with(b"\x1b[") {
            let end = bytes[i + 2..]
                .iter()
                .position(|byte| (0x40..=0x7e).contains(byte))
                .map(|end| i + 2 + end)
                .unwrap_or_else(|| {
                    panic!("unterminated CSI in {:?}", String::from_utf8_lossy(bytes))
                });
            assert_eq!(bytes[end], b'm', "doctor output may use SGR styling only");
            i = end + 1;
        } else {
            stripped.push(bytes[i]);
            i += 1;
        }
    }
    assert!(
        !stripped.contains(&b'\x1b'),
        "output may use SGR escapes only"
    );
    stripped
}

#[test]
fn theme_styles_only_eligible_tty_output() {
    let world = World::new();
    let plain = stdout(world.cmd().env("TERM", "xterm-256color").output().unwrap());
    assert!(
        !plain.contains('\x1b'),
        "redirected stdout must stay plain: {plain:?}"
    );

    for no_color in [None, Some("")] {
        let mut cmd = world.cmd();
        cmd.env("TERM", "xterm-256color");
        if let Some(value) = no_color {
            cmd.env("NO_COLOR", value);
        }
        let styled = pty_stdout(cmd);
        assert!(styled.contains(&b'\x1b'), "eligible TTY should be styled");
        assert!(
            styled
                .windows(b"\x1b[38;5;6m\x1b[1mPaths".len())
                .any(|part| part == b"\x1b[38;5;6m\x1b[1mPaths"),
            "report headings should be semantic cyan and bold"
        );
        let badge = b"\x1b[48;2;242;233;225m\x1b[38;2;87;82;121m Pi (core):";
        assert!(
            styled.windows(badge.len()).any(|part| part == badge),
            "status badge needs a background before its label"
        );
        assert_eq!(
            String::from_utf8(strip_sgr(&styled))
                .unwrap()
                .replace("\r\n", "\n"),
            plain,
            "color must not change report text"
        );
    }

    for (term, no_color) in [("xterm-256color", Some("1")), ("dumb", None)] {
        let mut cmd = world.cmd();
        cmd.env("TERM", term);
        if let Some(value) = no_color {
            cmd.env("NO_COLOR", value);
        }
        let output = pty_stdout(cmd);
        assert!(
            !output.contains(&b'\x1b'),
            "ineligible TTY must stay plain: {output:?}"
        );
        assert_eq!(
            String::from_utf8(output).unwrap().replace("\r\n", "\n"),
            plain,
            "TTY suppression must preserve report text"
        );
    }
}
