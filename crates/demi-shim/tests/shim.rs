//! End-to-end checks ported from spike S2b's `test.mjs`. Children are POSIX
//! `sh` scripts, so the same tests run on Linux and macOS.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use nix::sys::signal::{Signal, kill};
use nix::unistd::Pid;
use serde_json::{Value, json};
use tempfile::TempDir;

use demi_shim::paths as shim_paths;

const SHIM: &str = env!("CARGO_BIN_EXE_demi-shim");

/// Echoes stdin lines to stdout; exits 0 on stdin EOF.
const ECHO: &str = r#"while IFS= read -r l; do printf '%s\n' "$l"; done"#;

struct Env {
    runtime: TempDir,
    agents: TempDir,
}

impl Env {
    fn new() -> Env {
        // Short runtime path: macOS $TMPDIR is too long for sun_path.
        let runtime = tempfile::Builder::new()
            .prefix("dsh")
            .tempdir_in("/tmp")
            .unwrap();
        fs::set_permissions(runtime.path(), fs::Permissions::from_mode(0o700)).unwrap();
        Env {
            runtime,
            agents: tempfile::tempdir().unwrap(),
        }
    }

    fn dir(&self, id: &str) -> PathBuf {
        self.agents.path().join(id)
    }

    fn sock(&self, id: &str) -> PathBuf {
        shim_paths::shim_sock(self.runtime.path(), id)
    }

    fn start_with(
        &self,
        id: &str,
        dir: &Path,
        runtime: &Path,
        extra: &[&str],
        script: &str,
    ) -> (bool, String) {
        let out = Command::new(SHIM)
            .args(["--dir", dir.to_str().unwrap(), "--id", id, "--launch", "1"])
            .args(extra)
            .args(["--", "sh", "-c", script])
            .env("DEMI_RUNTIME_DIR", runtime)
            .output()
            .unwrap();
        (
            out.status.success(),
            String::from_utf8_lossy(&out.stdout).into_owned(),
        )
    }

    /// Starts a shim and returns `(shim_pid, child_pid)`.
    fn start(&self, id: &str, extra: &[&str], script: &str) -> Shim {
        let (ok, out) = self.start_with(id, &self.dir(id), self.runtime.path(), extra, script);
        assert!(ok, "shim {id} failed to start: {out}");
        let parts: Vec<&str> = out.split_whitespace().collect();
        assert_eq!(parts[0], "ready", "{out}");
        assert_eq!(Path::new(parts[3]), self.sock(id));
        Shim {
            pid: parts[1].parse().unwrap(),
            child: parts[2].parse().unwrap(),
            sock: self.sock(id),
            dir: self.dir(id),
        }
    }
}

struct Shim {
    pid: i32,
    child: i32,
    sock: PathBuf,
    dir: PathBuf,
}

impl Drop for Shim {
    fn drop(&mut self) {
        // Never leave processes behind, even when a test fails.
        let _ = nix::sys::signal::killpg(Pid::from_raw(self.child), Signal::SIGKILL);
        let _ = kill(Pid::from_raw(self.pid), Signal::SIGKILL);
    }
}

impl Shim {
    /// The log with receive times dropped: `<seq>\t<o|i|t|x>\t<line>` per line.
    /// Every time must be a plausible Unix-ms stamp.
    fn log(&self) -> String {
        let raw = fs::read_to_string(self.dir.join(shim_paths::events_log(1))).unwrap_or_default();
        raw.lines()
            .map(|l| {
                let f: Vec<&str> = l.splitn(4, '\t').collect();
                assert!(f[2].parse::<u64>().unwrap() > 1_600_000_000_000, "{l}");
                format!("{}\t{}\t{}\n", f[0], f[1], f[3])
            })
            .collect()
    }

    fn exit_json(&self) -> Option<Value> {
        let s = fs::read_to_string(self.dir.join(shim_paths::exit_json(1))).ok()?;
        Some(serde_json::from_str(&s).unwrap())
    }
}

fn alive(pid: i32) -> bool {
    kill(Pid::from_raw(pid), None).is_ok()
}

fn wait_for(timeout_ms: u64, mut f: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + Duration::from_millis(timeout_ms);
    while Instant::now() < end {
        if f() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    f()
}

fn ps(pid: i32, field: &str) -> String {
    let out = Command::new("ps")
        .args(["-o", field, "-p", &pid.to_string()])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// One log record: `<seq>\t<o|i|t|x>\t<unix ms>\t<line>`.
#[derive(Debug, Clone, PartialEq)]
struct Rec {
    seq: u64,
    dir: u8,
    body: Vec<u8>,
}

/// One line from the shim: a log record or a JSON message.
#[derive(Debug)]
enum Msg {
    Rec(Rec),
    Json(Value),
}

struct Client {
    r: BufReader<UnixStream>,
    w: UnixStream,
    /// Records that arrived while waiting for a reply.
    pending: Vec<Rec>,
}

impl Client {
    fn connect(sock: &Path) -> Client {
        let s = UnixStream::connect(sock).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        Client {
            w: s.try_clone().unwrap(),
            r: BufReader::new(s),
            pending: Vec::new(),
        }
    }

    fn send(&mut self, v: Value) {
        self.w.write_all(format!("{v}\n").as_bytes()).unwrap();
    }

    /// Next line, or `None` on EOF or timeout.
    fn next(&mut self) -> Option<Msg> {
        let mut buf = Vec::new();
        match self.r.read_until(b'\n', &mut buf) {
            Ok(0) | Err(_) => None,
            Ok(_) => {
                buf.pop();
                if buf.first() == Some(&b'{') {
                    Some(Msg::Json(serde_json::from_slice(&buf).unwrap()))
                } else {
                    let mut f = buf.splitn(4, |&b| b == b'\t');
                    let mut num = || std::str::from_utf8(f.next().unwrap()).unwrap().to_owned();
                    let seq = num().parse().unwrap();
                    let dir = num().as_bytes()[0];
                    assert!(num().parse::<u64>().is_ok());
                    let body = f.next().unwrap().to_vec();
                    Some(Msg::Rec(Rec { seq, dir, body }))
                }
            }
        }
    }

    /// Sends a request and returns its reply; records seen first are kept.
    fn req(&mut self, v: Value) -> Value {
        let op = v["op"].clone();
        self.send(v);
        loop {
            match self.next().expect("reply") {
                Msg::Rec(r) => self.pending.push(r),
                Msg::Json(j) if j.get("op") == Some(&op) || j.get("event").is_none() => return j,
                Msg::Json(_) => {}
            }
        }
    }

    /// Reads until the exit event, returning the records before it.
    fn until_exit(&mut self) -> (Vec<Rec>, Value) {
        let mut recs = std::mem::take(&mut self.pending);
        loop {
            match self.next().expect("exit event") {
                Msg::Rec(r) => recs.push(r),
                Msg::Json(j) if j["event"] == "exit" => return (recs, j),
                Msg::Json(_) => {}
            }
        }
    }

    /// Returns the next `n` records of either direction, keeping any
    /// surplus for later.
    fn records(&mut self, n: usize) -> Vec<Rec> {
        while self.pending.len() < n {
            match self.next().expect("record") {
                Msg::Rec(r) => self.pending.push(r),
                Msg::Json(_) => {}
            }
        }
        let rest = self.pending.split_off(n);
        std::mem::replace(&mut self.pending, rest)
    }

    /// Returns the next `n` stdout records, skipping stdin records.
    fn outputs(&mut self, n: usize) -> Vec<Rec> {
        let mut out = Vec::new();
        while out.len() < n {
            out.extend(self.records(1).into_iter().filter(|r| r.dir == b'o'));
        }
        out
    }
}

fn text(recs: &[Rec]) -> Vec<(u64, String)> {
    recs.iter()
        .map(|r| (r.seq, String::from_utf8(r.body.clone()).unwrap()))
        .collect()
}

#[test]
fn echo_round_trip_then_orderly_exit_and_ack() {
    let env = Env::new();
    let shim = env.start("a", &[], ECHO);
    assert!(alive(shim.pid) && alive(shim.child));

    let mut c = Client::connect(&shim.sock);
    assert_eq!(
        c.req(json!({"op": "read", "from": 1})),
        json!({"ok": true, "op": "read", "from": 1, "seq": 0})
    );
    // Each write is logged as an `i` record before its echo comes back.
    for i in 0..3u64 {
        let line = format!("m{i}");
        let reply = c.req(json!({"op": "write", "line": line}));
        assert_eq!(reply, json!({"ok": true, "op": "write", "seq": 2 * i + 1}));
        let got = c.records(2);
        assert_eq!(
            got.iter().map(|r| (r.seq, r.dir)).collect::<Vec<_>>(),
            [(2 * i + 1, b'i'), (2 * i + 2, b'o')]
        );
        assert!(got.iter().all(|r| r.body == line.as_bytes()));
    }

    // A tick is an empty, timed record.
    assert_eq!(c.req(json!({"op": "tick"}))["seq"], 7);
    let tick = c.records(1);
    assert_eq!((tick[0].seq, tick[0].dir, tick[0].body.len()), (7, b't', 0));

    let st = c.req(json!({"op": "status"}));
    assert_eq!(
        (st["childPid"].as_i64(), st["seq"].as_u64()),
        (Some(shim.child as i64), Some(7))
    );
    assert_eq!(st["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(
        c.req(json!({"op": "ack_exit"}))["error"],
        "child still running"
    );

    c.req(json!({"op": "close_stdin"}));
    let (_, exit) = c.until_exit();
    assert_eq!(
        (
            exit["code"].as_i64(),
            exit["signal"].is_null(),
            exit["lastSeq"].as_u64()
        ),
        (Some(0), true, Some(7))
    );
    assert!(wait_for(3000, || !alive(shim.child)));
    let ej = shim.exit_json().expect("exit.1.json");
    assert_eq!(ej["lastSeq"], 7);
    assert!(!shim.dir.join(shim_paths::exit_json_tmp(1)).exists());

    // After exit: writes fail, single-pid signals are refused, group signals are allowed.
    assert_eq!(
        c.req(json!({"op": "write", "line": "late"}))["error"],
        "stdin closed"
    );
    assert_eq!(
        c.req(json!({"op": "signal", "sig": "SIGTERM"}))["error"],
        "child exited"
    );
    assert_eq!(c.req(json!({"op": "tick"}))["error"], "child exited");

    assert_eq!(c.req(json!({"op": "ack_exit"}))["ok"], true);
    assert!(
        wait_for(3000, || !alive(shim.pid)),
        "shim exits after ack_exit"
    );
    assert!(!shim.sock.exists() && !shim.dir.join(shim_paths::SHIM_SOCKET).exists());
    assert_eq!(
        shim.log(),
        "1\ti\tm0\n2\to\tm0\n3\ti\tm1\n4\to\tm1\n5\ti\tm2\n6\to\tm2\n7\tt\t\n"
    );
}

#[test]
fn drains_without_a_client_and_replays_from_any_seq() {
    let env = Env::new();
    let script = "i=1; while [ $i -le 1000 ]; do echo r$i; i=$((i+1)); done; exec cat";
    let shim = env.start("d", &[], script);
    assert!(
        wait_for(5000, || shim.log().lines().count() == 1000),
        "drained with no client"
    );

    let mut c = Client::connect(&shim.sock);
    assert_eq!(c.req(json!({"op": "read", "from": 700}))["from"], 700);
    let got = c.records(301);
    assert!(got.iter().enumerate().all(|(i, r)| r.seq == 700 + i as u64
        && r.dir == b'o'
        && r.body == format!("r{}", r.seq).into_bytes()));

    // Reconnecting resumes from the client's own cursor; out-of-range clamps.
    drop(c);
    let mut c = Client::connect(&shim.sock);
    assert_eq!(c.req(json!({"op": "read", "from": 0}))["from"], 1);
    assert_eq!(c.records(1)[0].seq, 1);
    let mut c = Client::connect(&shim.sock);
    assert_eq!(
        c.req(json!({"op": "read", "from": 5000})),
        json!({"ok": true, "op": "read", "from": 1001, "seq": 1000})
    );
    assert_eq!(c.req(json!({"op": "write", "line": "after"}))["seq"], 1001);
    assert_eq!(text(&c.outputs(1)), [(1002, "after".into())]);
    c.req(json!({"op": "close_stdin"}));
    c.until_exit();
    c.req(json!({"op": "ack_exit"}));
}

#[test]
fn detached_session_groups_and_permissions() {
    let env = Env::new();
    let shim = env.start("b", &[], ECHO);
    // The launcher already exited; the shim leads its own session, and the
    // child leads its own process group inside that session.
    assert_eq!(ps(shim.pid, "sid="), shim.pid.to_string());
    assert_eq!(ps(shim.child, "pgid="), shim.child.to_string());
    assert_eq!(ps(shim.child, "sid="), shim.pid.to_string());

    let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(env.runtime.path()), 0o700);
    assert_eq!(
        mode(&env.runtime.path().join(shim_paths::SHORT_SOCKETS_DIR)),
        0o700
    );
    assert_eq!(mode(&shim.sock), 0o600);
    assert_eq!(mode(&shim.dir.join(shim_paths::SHIM_SOCKET)), 0o600);
    assert_eq!(mode(&shim.dir.join(shim_paths::events_log(1))), 0o600);

    let (ok, out) = env.start_with("b", &shim.dir, env.runtime.path(), &[], ECHO);
    assert!(
        !ok && out.contains("shim.lock held") && out.contains("agent already has a live shim"),
        "{out}"
    );
}

#[test]
fn new_client_evicts_old_and_lf_writes_are_rejected() {
    let env = Env::new();
    let shim = env.start("e", &[], ECHO);
    let mut c1 = Client::connect(&shim.sock);
    c1.req(json!({"op": "status"}));
    let mut c2 = Client::connect(&shim.sock);
    assert_eq!(c2.req(json!({"op": "status"}))["ok"], true);
    assert!(c1.next().is_none(), "old client closed");

    assert_eq!(
        c2.req(json!({"op": "write", "line": "a\nb"}))["error"],
        "line must be a string without LF"
    );
    assert_eq!(c2.req(json!({"op": "write"}))["ok"], false);
    assert_eq!(c2.req(json!({"op": "nope"}))["error"], "unknown op nope");
    c2.send(json!("x"));
    c2.w.write_all(b"{not json\n").unwrap();
    assert!(matches!(c2.next(), Some(Msg::Json(j)) if j["error"] == "unknown op "));
    assert!(matches!(c2.next(), Some(Msg::Json(j)) if j["error"] == "bad json"));
    let log = fs::read_to_string(shim.dir.join("shim.log")).unwrap();
    assert!(log.contains("evicted previous client"), "{log}");
}

#[test]
fn large_records_and_unicode_separators_are_byte_exact() {
    let env = Env::new();
    // A 2 MiB line, then a line holding raw U+2028 and U+2029.
    let script = r"head -c 2097152 /dev/zero | tr '\0' a; echo; printf 'x\342\200\250y\342\200\251z\n'; exec cat";
    let shim = env.start("u", &[], script);
    let mut c = Client::connect(&shim.sock);
    c.req(json!({"op": "read", "from": 1}));
    let recs = c.records(2);
    assert_eq!(recs[0].body.len(), 2 * 1024 * 1024);
    assert!(recs[0].body.iter().all(|&b| b == b'a'));
    assert_eq!(text(&recs[1..]), [(2, "x\u{2028}y\u{2029}z".to_owned())]);
    let raw = fs::read(shim.dir.join(shim_paths::events_log(1))).unwrap();
    assert!(raw.ends_with("\tx\u{2028}y\u{2029}z\n".as_bytes()));
    assert!(shim.log().ends_with("2\to\tx\u{2028}y\u{2029}z\n"));
}

#[test]
fn replay_and_live_catch_up_reuse_chunks_without_changing_bytes_or_exit_order() {
    // Keep timestamps, framing, non-UTF-8 bytes and empty payloads intact.
    fn raw_records(c: &mut Client, n: usize) -> Vec<u8> {
        let mut raw = Vec::new();
        for _ in 0..n {
            loop {
                let mut line = Vec::new();
                assert!(c.r.read_until(b'\n', &mut line).unwrap() > 0);
                if line.first() != Some(&b'{') {
                    raw.extend(line);
                    break;
                }
                let reply: Value = serde_json::from_slice(&line).unwrap();
                assert_eq!(reply["ok"], true, "no exit before the final record");
            }
        }
        raw
    }

    let env = Env::new();
    // Each large record spans multiple 64 KiB chunks, ending with a short
    // chunk; the final stdout line has no LF. Input gates separate wakes.
    let script = r#"head -c 131073 /dev/zero | tr '\0' a; printf '\n\342\200\250\r\t\377\n'; while IFS= read -r l; do head -c 131073 /dev/zero | tr '\0' "$l"; printf '\r\t\377\n'; done; head -c 131075 /dev/zero | tr '\0' z"#;
    let shim = env.start("chunks", &[], script);
    let path = shim.dir.join(shim_paths::events_log(1));
    assert!(wait_for(5000, || fs::read(&path)
        .unwrap_or_default()
        .iter()
        .filter(|&&b| b == b'\n')
        .count()
        == 2));

    let mut c = Client::connect(&shim.sock);
    assert_eq!(c.req(json!({"op": "read", "from": 1}))["seq"], 2);
    let mut raw = raw_records(&mut c, 2);
    assert_eq!(raw, fs::read(&path).unwrap());
    let first_record_len = raw.iter().position(|&b| b == b'\n').unwrap() + 1;
    for line in ["b", "c"] {
        c.send(json!({"op": "write", "line": line}));
        raw.extend(raw_records(&mut c, 2));
        assert_eq!(raw, fs::read(&path).unwrap());
    }
    c.send(json!({"op": "tick"}));
    raw.extend(raw_records(&mut c, 1));
    assert_eq!(raw, fs::read(&path).unwrap());

    // Resume at a record boundary on a fresh connection, then follow live.
    drop(c);
    let mut c = Client::connect(&shim.sock);
    assert_eq!(c.req(json!({"op": "read", "from": 2}))["from"], 2);
    assert_eq!(raw_records(&mut c, 6), raw[first_record_len..]);
    c.send(json!({"op": "close_stdin"}));
    raw.extend(raw_records(&mut c, 1));
    assert!(matches!(c.next(), Some(Msg::Json(j)) if j["event"] == "exit" && j["lastSeq"] == 8));
    assert_eq!(raw, fs::read(&path).unwrap());
    assert!(raw.ends_with(&[vec![b'z'; 131075], vec![b'\n']].concat()));

    // An already-exited launch also sends its exit only after all chunks;
    // resetting the cursor on the same connection replays the same bytes.
    drop(c);
    let mut c = Client::connect(&shim.sock);
    for _ in 0..2 {
        assert_eq!(c.req(json!({"op": "read", "from": 1}))["seq"], 8);
        assert_eq!(raw_records(&mut c, 8), raw);
        assert!(
            matches!(c.next(), Some(Msg::Json(j)) if j["event"] == "exit" && j["lastSeq"] == 8)
        );
    }
    assert_eq!(c.req(json!({"op": "ack_exit"}))["ok"], true);
}

#[test]
fn oversized_records_keep_only_size_and_head() {
    let env = Env::new();
    // 8 MiB exactly (whole), 8 MiB + 1 (oversized), then a normal line.
    let script = r"head -c 8388608 /dev/zero | tr '\0' a; echo; head -c 8388609 /dev/zero | tr '\0' b; echo; echo after; exec cat";
    let shim = env.start("x", &[], script);
    let mut c = Client::connect(&shim.sock);
    c.req(json!({"op": "read", "from": 1}));
    let recs = c.records(3);
    assert_eq!((recs[0].dir, recs[0].body.len()), (b'o', 8 << 20));
    assert_eq!(recs[1].dir, b'x');
    let mut want = b"8388609\t".to_vec();
    want.extend([b'b'; 1024]);
    assert_eq!(recs[1].body, want);
    assert_eq!(text(&recs[2..]), [(3, "after".to_owned())]);
    let size = fs::metadata(shim.dir.join(shim_paths::events_log(1)))
        .unwrap()
        .len();
    assert!(
        size < (8 << 20) + 4096,
        "the oversized line is not logged: {size}"
    );
}

#[test]
fn group_signal_reaches_grandchildren() {
    let env = Env::new();
    let shim = env.start("g", &[], "sleep 300 & echo $!; wait");
    let mut c = Client::connect(&shim.sock);
    c.req(json!({"op": "read", "from": 1}));
    let gc: i32 = String::from_utf8(c.records(1)[0].body.clone())
        .unwrap()
        .parse()
        .unwrap();
    assert!(alive(gc));
    assert_eq!(ps(gc, "pgid="), shim.child.to_string());

    assert_eq!(
        c.req(json!({"op": "signal", "sig": "SIGTERM", "group": true}))["ok"],
        true
    );
    let (_, exit) = c.until_exit();
    assert_eq!(exit["signal"], "SIGTERM");
    assert!(wait_for(3000, || !alive(gc) && !alive(shim.child)));
    assert_eq!(
        c.req(json!({"op": "signal", "sig": "BOGUS"}))["error"],
        "unknown signal"
    );
    c.req(json!({"op": "ack_exit"}));
}

#[test]
fn killed_shim_leaves_interrupted_state_and_relaunch_repairs_the_log() {
    let env = Env::new();
    let shim = env.start("k", &[], ECHO);
    let mut c = Client::connect(&shim.sock);
    c.req(json!({"op": "read", "from": 1}));
    c.req(json!({"op": "write", "line": "one"}));
    c.outputs(1);

    kill(Pid::from_raw(shim.pid), Signal::SIGKILL).unwrap();
    assert!(
        wait_for(3000, || !alive(shim.child)),
        "child sees stdin EOF and exits"
    );
    assert!(shim.exit_json().is_none(), "no exit file means interrupted");
    assert!(shim.sock.exists(), "stale short socket is left behind");

    // A torn tail from the crash is truncated; the seq continues.
    fs::OpenOptions::new()
        .append(true)
        .open(shim.dir.join(shim_paths::events_log(1)))
        .unwrap()
        .write_all(b"3\to\t1\ttorn")
        .unwrap();
    let again = env.start("k", &[], ECHO);
    let mut c = Client::connect(&again.sock);
    assert_eq!(c.req(json!({"op": "write", "line": "two"}))["seq"], 3);
    c.req(json!({"op": "read", "from": 1}));
    assert_eq!(text(&c.outputs(2)), [(2, "one".into()), (4, "two".into())]);
    assert_eq!(again.log(), "1\ti\tone\n2\to\tone\n3\ti\ttwo\n4\to\ttwo\n");
    c.req(json!({"op": "close_stdin"}));
    c.until_exit();
    c.req(json!({"op": "ack_exit"}));
}

#[test]
fn unacked_exit_lingers_then_cleans_up() {
    let env = Env::new();
    let shim = env.start("t", &["--linger-secs", "1"], "echo bye");
    assert!(wait_for(3000, || shim.exit_json().is_some()));
    assert!(alive(shim.pid), "lingers for a client");
    assert!(
        wait_for(4000, || !alive(shim.pid)),
        "exits after the linger timeout"
    );
    assert!(!shim.sock.exists());
    assert_eq!(shim.log(), "1\to\tbye\n");
}

#[test]
fn unterminated_final_line_becomes_a_record() {
    let env = Env::new();
    let shim = env.start("f", &[], "printf 'a\\nno-newline'");
    let mut c = Client::connect(&shim.sock);
    c.req(json!({"op": "read", "from": 1}));
    let (recs, exit) = c.until_exit();
    assert_eq!(text(&recs), [(1, "a".into()), (2, "no-newline".into())]);
    assert_eq!(exit["lastSeq"], 2);
    c.req(json!({"op": "ack_exit"}));
}

#[test]
fn path_limits_and_runtime_dir_checks() {
    let env = Env::new();
    // A long agent dir works because the shim binds a relative path after chdir.
    let long = env.agents.path().join("x".repeat(120));
    let (ok, out) = env.start_with("l", &long, env.runtime.path(), &[], "exit 0");
    assert!(ok, "{out}");
    let shim_pid: i32 = out.split_whitespace().nth(1).unwrap().parse().unwrap();
    let mut c = Client::connect(&env.sock("l"));
    c.req(json!({"op": "read", "from": 1}));
    c.until_exit();
    c.req(json!({"op": "ack_exit"}));
    assert!(wait_for(3000, || !alive(shim_pid)));

    let long_rt = env.runtime.path().join("z".repeat(100));
    let (ok, out) = env.start_with("lr", &env.dir("lr"), &long_rt, &[], "exit 0");
    assert!(!ok && out.contains("> 103 bytes"), "{out}");

    let open_rt = env.runtime.path().join("open");
    fs::create_dir(&open_rt).unwrap();
    fs::set_permissions(&open_rt, fs::Permissions::from_mode(0o755)).unwrap();
    let (ok, out) = env.start_with("o", &env.dir("o"), &open_rt, &[], "exit 0");
    assert!(!ok && out.contains("must be a 0700 directory"), "{out}");
}

#[test]
fn eviction_mid_write_does_not_tear_stdin_lines() {
    let env = Env::new();
    // The child starts reading only after a second, so a 200 KiB line fills
    // the pipe and the write is still in flight when the next client evicts.
    let shim = env.start("w", &[], &format!("sleep 1; {ECHO}"));
    let big = "x".repeat(200 * 1024);
    let mut c1 = Client::connect(&shim.sock);
    c1.send(json!({"op": "write", "line": big}));
    std::thread::sleep(Duration::from_millis(200));
    let mut c2 = Client::connect(&shim.sock);
    assert_eq!(c2.req(json!({"op": "write", "line": "small"}))["ok"], true);
    c2.req(json!({"op": "read", "from": 1}));
    // Both inputs are whole and logged in write order, then both echoes.
    let recs = c2.records(4);
    let dirs: Vec<u8> = recs.iter().map(|r| r.dir).collect();
    assert_eq!(dirs.iter().filter(|&&d| d == b'i').count(), 2);
    let outs: Vec<&Rec> = recs.iter().filter(|r| r.dir == b'o').collect();
    assert_eq!(outs[0].body.len(), big.len());
    assert!(outs[0].body.iter().all(|&b| b == b'x'));
    assert_eq!(outs[1].body, b"small");
    c2.req(json!({"op": "close_stdin"}));
    c2.until_exit();
    c2.req(json!({"op": "ack_exit"}));
}
