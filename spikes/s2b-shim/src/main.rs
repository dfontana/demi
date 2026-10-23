//! demi-shim spike (S2b): protocol-ignorant per-agent process holder. Port of spikes/s2-shim/shim.mjs.
//! Usage: demi-shim --dir <agentDir> --id <agent-id> --launch <n> [--linger-secs S] -- <argv...>
//! Forks; the foreground parent prints "ready <shim-pid> <child-pid> <short-sock>" (exit 0) or the
//! error (exit 1) once the detached shim is listening, so launchers get a synchronous, fail-closed start.
//! Files in agentDir: shim.lock shim.sock shim.log events.<n>.log stderr.<n>.log exit.<n>.json.
//! Short socket: $DEMI_RUNTIME_DIR (default /tmp/demi-<uid>)/s/<id>.sock. Protocol: see DESIGN §4.
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{DirBuilderExt, FileExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Stdio, exit};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use nix::fcntl::{Flock, FlockArg};
use nix::sys::signal::{self, SigHandler, Signal, killpg};
use nix::sys::stat::{Mode, umask};
use nix::unistd::{self, ForkResult, Pid};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader as ABufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::process::{ChildStdin, Command};
use tokio::sync::watch;

const SUN_PATH_MAX: usize = 103; // macOS sun_path is 104 bytes incl. NUL (Linux 108): use the smaller.
const INDEX_EVERY: u64 = 256; // sparse index: byte offset of every 256th record
const CHUNK: u64 = 64 * 1024;
const EOF_GRACE: Duration = Duration::from_secs(5); // grandchildren may hold stdout open after exit

type Res<T> = Result<T, String>;
fn err<E: std::fmt::Display>(ctx: &str) -> impl FnOnce(E) -> String + '_ {
    move |e| format!("{ctx}: {e}")
}

struct Opts {
    dir: PathBuf,
    id: String,
    launch: u64,
    linger: Duration,
    argv: Vec<String>,
}

struct Log {
    file: File,
    size: u64,
    seq: u64,
    sparse: Vec<u64>,
    exit: Option<Value>,
    stopped: bool,
}

struct Shared {
    log: Mutex<Log>,
    reader: File,
    bump: watch::Sender<u64>,
    stdin: tokio::sync::Mutex<Option<ChildStdin>>,
    child: i32,
    client: Mutex<Option<tokio::task::AbortHandle>>,
    diag: Mutex<File>,
    socks: [PathBuf; 2],
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

impl Shared {
    fn diag(&self, m: &str) {
        let _ = writeln!(self.diag.lock().unwrap(), "{} {m}", now());
    }
    fn notify(&self) {
        self.bump.send_modify(|g| *g += 1);
    }
    fn append(&self, line: &[u8]) {
        let mut l = self.log.lock().unwrap();
        if l.stopped {
            return;
        }
        l.seq += 1;
        if (l.seq - 1).is_multiple_of(INDEX_EVERY) {
            let s = l.size;
            l.sparse.push(s);
        }
        let mut rec = Vec::with_capacity(line.len() + 24);
        rec.extend_from_slice(format!("{}\t", l.seq).as_bytes());
        rec.extend_from_slice(line);
        rec.push(b'\n');
        if let Err(e) = l.file.write_all(&rec) {
            drop(l);
            self.diag(&format!("log write: {e}"));
            return;
        }
        l.size += rec.len() as u64;
        drop(l);
        self.notify();
    }
    /// Clamp `from` to 1..=seq+1 and find its byte offset (sparse index + forward scan).
    fn locate(&self, from: u64) -> io::Result<(u64, u64)> {
        let l = self.log.lock().unwrap();
        let from = from.clamp(1, l.seq + 1);
        if from == l.seq + 1 {
            return Ok((from, l.size));
        }
        let k = (from - 1) / INDEX_EVERY;
        let mut off = l.sparse[k as usize];
        let mut r = BufReader::new(self.reader.try_clone()?);
        r.seek(SeekFrom::Start(off))?;
        let mut buf = Vec::new();
        for _ in k * INDEX_EVERY + 1..from {
            buf.clear();
            off += r.read_until(b'\n', &mut buf)? as u64;
        }
        Ok((from, off))
    }
    fn cleanup_and_exit(&self, why: &str) -> ! {
        self.diag(why);
        for s in &self.socks {
            let _ = fs::remove_file(s);
        }
        exit(0)
    }
}

fn parse_args() -> Res<Opts> {
    let a: Vec<String> = std::env::args().collect();
    let sep = a
        .iter()
        .position(|x| x == "--")
        .ok_or("missing -- <argv>")?;
    let get = |k: &str| {
        a[..sep]
            .iter()
            .position(|x| x == k)
            .and_then(|i| a.get(i + 1))
            .cloned()
    };
    let argv = a[sep + 1..].to_vec();
    let id = get("--id").ok_or("missing --id")?;
    if argv.is_empty() || id.is_empty() || id.contains('/') {
        return Err("bad --id or empty argv".into());
    }
    Ok(Opts {
        dir: get("--dir").ok_or("missing --dir")?.into(),
        id,
        launch: get("--launch")
            .ok_or("missing --launch")?
            .parse()
            .map_err(err("--launch"))?,
        linger: Duration::from_secs(
            get("--linger-secs")
                .map_or(Ok(86_400), |s| s.parse())
                .map_err(err("--linger-secs"))?,
        ),
        argv,
    })
}

fn main() {
    let o = parse_args().unwrap_or_else(|e| {
        eprintln!("usage: demi-shim --dir D --id ID --launch N [--linger-secs S] -- argv...\n{e}");
        exit(2)
    });
    let (mut rd, wr) = io::pipe().expect("pipe"); // O_CLOEXEC: the harness never inherits it
    // SAFETY: single-threaded here (no runtime yet); the child continues as the shim.
    match unsafe { unistd::fork() }.expect("fork") {
        ForkResult::Parent { .. } => {
            drop(wr);
            let mut s = String::new();
            let _ = rd.read_to_string(&mut s);
            print!("{s}");
            exit(if s.starts_with("ready ") { 0 } else { 1 });
        }
        ForkResult::Child => drop(rd),
    }
    let mut wr = Some(wr);
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    rt.block_on(async move {
        if let Err(e) = run(o, &mut wr).await {
            let _ = wr.map(|mut w| writeln!(w, "error: {e}"));
            exit(1);
        }
    });
}

fn private_dir(p: &Path) -> Res<()> {
    if let Err(e) = DirBuilder::new().mode(0o700).create(p)
        && e.kind() != io::ErrorKind::AlreadyExists
    {
        return Err(format!("mkdir {}: {e}", p.display()));
    }
    let m = fs::symlink_metadata(p).map_err(err("stat runtime dir"))?;
    if !m.is_dir() || m.uid() != unistd::getuid().as_raw() || m.mode() & 0o077 != 0 {
        return Err(format!(
            "{} must be a 0700 directory owned by us",
            p.display()
        ));
    }
    Ok(())
}

fn open_log(path: &str) -> Res<Log> {
    let file = OpenOptions::new()
        .read(true)
        .append(true)
        .create(true)
        .mode(0o600)
        .open(path)
        .map_err(err(path))?;
    let (mut size, mut seq, mut sparse, mut buf) = (0u64, 0u64, Vec::new(), Vec::new());
    let mut r = BufReader::new(&file);
    loop {
        // relaunch with the same launch number: rebuild the sparse index, drop a torn tail
        buf.clear();
        let n = r.read_until(b'\n', &mut buf).map_err(err("scan log"))?;
        if n == 0 || buf.last() != Some(&b'\n') {
            break;
        }
        if seq.is_multiple_of(INDEX_EVERY) {
            sparse.push(size);
        }
        seq += 1;
        size += n as u64;
    }
    file.set_len(size).map_err(err("truncate torn tail"))?;
    Ok(Log {
        file,
        size,
        seq,
        sparse,
        exit: None,
        stopped: false,
    })
}

fn bind(path: &Path) -> Res<UnixListener> {
    let _ = fs::remove_file(path); // stale socket; safe because we hold the flock
    let l = UnixListener::bind(path).map_err(err("bind"))?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).map_err(err("chmod sock"))?;
    Ok(l)
}

async fn run(o: Opts, ready: &mut Option<io::PipeWriter>) -> Res<()> {
    unistd::setsid().map_err(err("setsid"))?;
    let null = File::options()
        .read(true)
        .write(true)
        .open("/dev/null")
        .map_err(err("/dev/null"))?;
    let _ = (
        unistd::dup2_stdin(&null),
        unistd::dup2_stdout(&null),
        unistd::dup2_stderr(&null),
    );
    // SAFETY: setting SIG_IGN installs no handler code.
    unsafe { signal::signal(Signal::SIGHUP, SigHandler::SigIgn) }.map_err(err("SIGHUP"))?;
    let old_umask = umask(Mode::from_bits_truncate(0o077));
    let child_cwd = std::env::current_dir().map_err(err("cwd"))?;
    let uid = unistd::getuid().as_raw();

    let runtime: PathBuf = std::env::var_os("DEMI_RUNTIME_DIR")
        .map_or_else(|| format!("/tmp/demi-{uid}").into(), Into::into);
    let short = runtime.join("s").join(format!("{}.sock", o.id));
    if short.as_os_str().len() > SUN_PATH_MAX {
        return Err(format!(
            "socket path {} > {SUN_PATH_MAX} bytes",
            short.display()
        ));
    }
    private_dir(&runtime)?;
    private_dir(&runtime.join("s"))?;
    fs::create_dir_all(&o.dir).map_err(err("agent dir"))?;
    std::env::set_current_dir(&o.dir).map_err(err("chdir"))?; // relative names from here on

    let lockf = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open("shim.lock")
        .map_err(err("shim.lock"))?;
    let _lock = Flock::lock(lockf, FlockArg::LockExclusiveNonblock)
        .map_err(|(_, e)| format!("shim.lock held ({e}): agent already has a live shim"))?;
    let diag = OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .open("shim.log")
        .map_err(err("shim.log"))?;
    let n = o.launch;
    let log = open_log(&format!("events.{n}.log"))?;
    let reader = File::open(format!("events.{n}.log")).map_err(err("log reader"))?;
    let listeners = [bind(Path::new("shim.sock"))?, bind(&short)?];

    let stderr = OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .open(format!("stderr.{n}.log"))
        .map_err(err("stderr log"))?;
    let mut cmd = Command::new(&o.argv[0]);
    cmd.args(&o.argv[1..])
        .current_dir(&child_cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(stderr)
        .process_group(0);
    // SAFETY: umask and signal(SIG_DFL) are async-signal-safe; undo the shim's own settings for the harness.
    unsafe {
        cmd.pre_exec(move || {
            umask(old_umask);
            let _ = signal::signal(Signal::SIGHUP, SigHandler::SigDfl);
            Ok(())
        });
    }
    let mut child = cmd.spawn().map_err(err("spawn harness"))?;
    let child_pid = child.id().ok_or("no child pid")? as i32;
    let stdout = child.stdout.take().ok_or("no stdout")?;
    let sh = Arc::new(Shared {
        log: Mutex::new(log),
        reader,
        bump: watch::channel(0).0,
        stdin: tokio::sync::Mutex::new(child.stdin.take()),
        child: child_pid,
        client: Mutex::new(None),
        diag: Mutex::new(diag),
        socks: ["shim.sock".into(), short.clone()],
    });
    sh.diag(&format!(
        "shim pid={} child pid={child_pid} launch={n} argv={:?}",
        std::process::id(),
        o.argv
    ));

    // Always drain stdout (LF-only framing): the log file is the buffer, the child is never throttled.
    let s2 = sh.clone();
    let mut drain = tokio::spawn(async move {
        let mut r = ABufReader::with_capacity(CHUNK as usize, stdout);
        let mut line = Vec::new();
        loop {
            line.clear();
            match r.read_until(b'\n', &mut line).await {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    if line.last() == Some(&b'\n') {
                        line.pop();
                    }
                    s2.append(&line); // an unterminated final line is flushed as a record too
                    if line.capacity() > 1 << 20 {
                        line = Vec::new();
                    } // don't pin a 2 MiB buffer
                }
            }
        }
    });
    let s3 = sh.clone();
    tokio::spawn(async move {
        let st = child.wait().await;
        if tokio::time::timeout(EOF_GRACE, &mut drain).await.is_err() {
            drain.abort();
            s3.diag("stdout still open after exit; stopped draining");
        }
        let (code, sig) = match &st {
            Ok(s) => (
                s.code(),
                s.signal()
                    .and_then(|x| Signal::try_from(x).ok())
                    .map(|x| x.as_str()),
            ),
            Err(_) => (None, None),
        };
        let info = {
            let mut l = s3.log.lock().unwrap();
            l.stopped = true;
            let info = json!({"code": code, "signal": sig, "lastSeq": l.seq, "at": now()});
            l.exit = Some(info.clone());
            info
        };
        let tmp = format!("exit.{n}.json.tmp");
        if let Err(e) = fs::write(&tmp, format!("{info}\n"))
            .and_then(|_| fs::rename(&tmp, format!("exit.{n}.json")))
        {
            s3.diag(&format!("exit.json: {e}"));
        }
        s3.diag(&format!("child exited {info}; lingering until ack_exit"));
        s3.notify();
        tokio::time::sleep(o.linger).await;
        s3.cleanup_and_exit("linger timeout; shutting down");
    });

    for l in listeners {
        tokio::spawn(accept_loop(sh.clone(), l, uid));
    }
    let mut w = ready.take().ok_or("ready pipe")?; // dropping it releases the foreground parent
    writeln!(
        w,
        "ready {} {child_pid} {}",
        std::process::id(),
        short.display()
    )
    .map_err(err("ready pipe"))?;
    drop(w);
    std::future::pending::<()>().await;
    Ok(())
}

async fn accept_loop(sh: Arc<Shared>, l: UnixListener, uid: u32) {
    loop {
        let Ok((s, _)) = l.accept().await else {
            continue;
        };
        match s.peer_cred() {
            // SO_PEERCRED on Linux, getpeereid on macOS (inside tokio/mio)
            Ok(c) if c.uid() == uid => {}
            c => {
                sh.diag(&format!("rejected peer {c:?}"));
                continue;
            }
        }
        let h = tokio::spawn(client(sh.clone(), s));
        if let Some(old) = sh.client.lock().unwrap().replace(h.abort_handle())
            && !old.is_finished()
        {
            old.abort();
            sh.diag("evicted previous client");
        }
        sh.diag("client connected");
    }
}

async fn client(sh: Arc<Shared>, s: UnixStream) {
    let r = serve(&sh, s).await;
    sh.diag(&format!(
        "client disconnected ({})",
        r.err().map_or("eof".into(), |e| e.to_string())
    ));
}

async fn serve(sh: &Shared, s: UnixStream) -> io::Result<()> {
    let (rh, mut wh) = s.into_split();
    let mut rh = ABufReader::new(rh);
    let mut rx = sh.bump.subscribe();
    let (mut cursor, mut exit_sent, mut buf) = (None::<u64>, false, Vec::new());
    loop {
        rx.borrow_and_update();
        if let Some(off) = cursor.as_mut() {
            // copy whole records [off, size) from the file; size is record-aligned
            let (size, ex) = {
                let l = sh.log.lock().unwrap();
                (l.size, l.exit.clone())
            };
            let mut chunk = vec![0u8; CHUNK as usize];
            while *off < size {
                let k = CHUNK.min(size - *off) as usize;
                sh.reader.read_exact_at(&mut chunk[..k], *off)?;
                wh.write_all(&chunk[..k]).await?;
                *off += k as u64;
            }
            if let (Some(e), false) = (ex, exit_sent) {
                exit_sent = true;
                let mut ev = json!({"event": "exit"});
                ev.as_object_mut()
                    .unwrap()
                    .extend(e.as_object().unwrap().clone());
                wh.write_all(format!("{ev}\n").as_bytes()).await?;
            }
        }
        tokio::select! { // read_until keeps partial input in `buf` if the other branch wins
            r = rh.read_until(b'\n', &mut buf) => {
                if r? == 0 { return Ok(()); }
                let req = std::mem::take(&mut buf);
                let (reply, ack) = handle(sh, &req, &mut cursor, &mut exit_sent).await;
                wh.write_all(format!("{reply}\n").as_bytes()).await?;
                if ack { wh.shutdown().await.ok(); sh.cleanup_and_exit("exit acknowledged; shutting down"); }
            }
            _ = rx.changed() => {}
        }
    }
}

async fn handle(
    sh: &Shared,
    req: &[u8],
    cursor: &mut Option<u64>,
    exit_sent: &mut bool,
) -> (Value, bool) {
    let Ok(req) = serde_json::from_slice::<Value>(req) else {
        return (json!({"ok": false, "error": "bad json"}), false);
    };
    let op = req["op"].as_str().unwrap_or("").to_owned();
    let fail = |e: String| (json!({"ok": false, "op": op, "error": e}), false);
    let exited = sh.log.lock().unwrap().exit.is_some();
    match op.as_str() {
        "read" => match sh.locate(req["from"].as_u64().unwrap_or(1)) {
            Ok((from, off)) => {
                *cursor = Some(off);
                *exit_sent = false;
                (
                    json!({"ok": true, "op": op, "from": from, "seq": sh.log.lock().unwrap().seq}),
                    false,
                )
            }
            Err(e) => fail(e.to_string()),
        },
        "write" => {
            let Some(line) = req["line"].as_str().filter(|l| !l.contains('\n')) else {
                return fail("line must be a string without LF".into());
            };
            let mut g = sh.stdin.lock().await;
            match g.as_mut() {
                Some(w) if !exited => match w.write_all(format!("{line}\n").as_bytes()).await {
                    Ok(()) => (json!({"ok": true, "op": op}), false),
                    Err(e) => {
                        *g = None;
                        fail(e.to_string())
                    }
                },
                _ => fail("stdin closed".into()),
            }
        }
        "signal" => {
            let Ok(sig) = req["sig"].as_str().unwrap_or("SIGTERM").parse::<Signal>() else {
                return fail("unknown signal".into());
            };
            let group = req["group"].as_bool().unwrap_or(false);
            // The pgid stays reserved while any member lives, so a group signal is still safe after exit.
            if exited && !group {
                return fail("child exited".into());
            }
            let r = if group {
                killpg(Pid::from_raw(sh.child), sig)
            } else {
                signal::kill(Pid::from_raw(sh.child), sig)
            };
            match r {
                Ok(()) => (json!({"ok": true, "op": op}), false),
                Err(e) => fail(e.to_string()),
            }
        }
        "status" => {
            let l = sh.log.lock().unwrap();
            (
                json!({"ok": true, "op": op, "version": env!("CARGO_PKG_VERSION"), "shimPid": std::process::id(),
                    "childPid": sh.child, "pgid": sh.child, "seq": l.seq, "exit": l.exit}),
                false,
            )
        }
        "close_stdin" => {
            *sh.stdin.lock().await = None;
            (json!({"ok": true, "op": op}), false)
        }
        "ack_exit" if exited => (json!({"ok": true, "op": op}), true),
        "ack_exit" => fail("child still running".into()),
        _ => (
            json!({"ok": false, "error": format!("unknown op {op}")}),
            false,
        ),
    }
}
