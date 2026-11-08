use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{FileExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Stdio, exit};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use nix::fcntl::{Flock, FlockArg};
use nix::sys::signal::{self, SigHandler, Signal, killpg};
use nix::sys::stat::{Mode, umask};
use nix::unistd::{self, Pid};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::process::{ChildStdin, Command};
use tokio::sync::{mpsc, oneshot, watch};

use crate::ShimRequest;
use crate::fsutil::private_dir;
use crate::log::{Dir, Log, MAX_RECORD, read_capped};
use crate::paths::{
    SHIM_LOCK, SHIM_LOG, SHIM_SOCKET, SHORT_SOCKETS_DIR, events_log, exit_json, exit_json_tmp,
    shim_sock, stderr_log,
};
use crate::{Opts, Res, SUN_PATH_MAX, err};

const CHUNK: usize = 64 * 1024;
/// Grandchildren may hold stdout open after the child exits.
const EOF_GRACE: Duration = Duration::from_secs(5);

/// A line for the harness and where to report the write's result: the seq
/// of the line's `i` record.
type StdinTx = mpsc::UnboundedSender<(Vec<u8>, oneshot::Sender<io::Result<u64>>)>;

struct Shared {
    log: Mutex<Log>,
    reader: File,
    bump: watch::Sender<u64>,
    /// Lines for the harness's stdin. A dedicated task owns the pipe, so a
    /// write finishes whole even if the requesting client is evicted.
    stdin: Mutex<Option<StdinTx>>,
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

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

impl Shared {
    fn diag(&self, m: &str) {
        let _ = writeln!(self.diag.lock().unwrap(), "{} {m}", now());
    }

    fn notify(&self) {
        self.bump.send_modify(|g| *g += 1);
    }

    fn append(&self, dir: Dir, line: &[u8]) -> io::Result<Option<u64>> {
        let r = self.log.lock().unwrap().append(dir, now_ms(), line);
        match &r {
            Ok(Some(_)) => self.notify(),
            Ok(None) => {}
            Err(e) => self.diag(&format!("log write: {e}")),
        }
        r
    }

    fn cleanup_and_exit(&self, why: &str) -> ! {
        self.diag(why);
        for s in &self.socks {
            let _ = fs::remove_file(s);
        }
        exit(0)
    }
}

fn bind(path: &Path) -> Res<UnixListener> {
    // A stale socket; removing it is safe because we hold the flock.
    let _ = fs::remove_file(path);
    let l = UnixListener::bind(path).map_err(err("bind"))?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).map_err(err("chmod sock"))?;
    Ok(l)
}

fn private_file(path: impl AsRef<Path>) -> Res<File> {
    let path = path.as_ref();
    OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .open(path)
        .map_err(|e| format!("{}: {e}", path.display()))
}

pub(crate) async fn run(o: Opts, ready: &mut Option<io::PipeWriter>) -> Res<()> {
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
    // SAFETY: SIG_IGN installs no handler code.
    #[allow(unsafe_code)]
    unsafe { signal::signal(Signal::SIGHUP, SigHandler::SigIgn) }.map_err(err("SIGHUP"))?;
    let old_umask = umask(Mode::from_bits_truncate(0o077));
    let child_cwd = std::env::current_dir().map_err(err("cwd"))?;
    let uid = unistd::getuid().as_raw();

    let runtime: PathBuf = std::env::var_os("DEMI_RUNTIME_DIR")
        .map_or_else(|| format!("/tmp/demi-{uid}").into(), Into::into);
    let short = shim_sock(&runtime, &o.id);
    if short.as_os_str().len() > SUN_PATH_MAX {
        return Err(format!(
            "socket path {} > {SUN_PATH_MAX} bytes",
            short.display()
        ));
    }
    private_dir(&runtime)?;
    private_dir(&runtime.join(SHORT_SOCKETS_DIR))?;
    fs::create_dir_all(&o.dir).map_err(err("agent dir"))?;
    // Relative names from here on, so long agent dirs never hit sun_path.
    std::env::set_current_dir(&o.dir).map_err(err("chdir"))?;

    let lockf = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(SHIM_LOCK)
        .map_err(err(SHIM_LOCK))?;
    let _lock = Flock::lock(lockf, FlockArg::LockExclusiveNonblock)
        .map_err(|(_, e)| format!("{SHIM_LOCK} held ({e}): agent already has a live shim"))?;
    let diag = private_file(SHIM_LOG)?;
    let n = o.launch;
    let events = events_log(n);
    let log = Log::open(&events)?;
    let reader = File::open(&events).map_err(err("log reader"))?;
    let listeners = [bind(Path::new(SHIM_SOCKET))?, bind(&short)?];

    let stderr = private_file(stderr_log(n))?;
    let mut cmd = Command::new(&o.argv[0]);
    cmd.args(&o.argv[1..])
        .current_dir(&child_cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(stderr)
        .process_group(0);
    // SAFETY: umask and signal(SIG_DFL) are async-signal-safe; they undo the
    // shim's own settings for the harness.
    #[allow(unsafe_code)]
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
        stdin: Mutex::new(None),
        child: child_pid,
        client: Mutex::new(None),
        diag: Mutex::new(diag),
        socks: [SHIM_SOCKET.into(), short.clone()],
    });
    *sh.stdin.lock().unwrap() = child.stdin.take().map(|w| stdin_writer(sh.clone(), w));
    sh.diag(&format!(
        "shim pid={} child pid={child_pid} launch={n} argv={:?}",
        std::process::id(),
        o.argv
    ));

    // Always drain stdout with LF-only framing, even with no client.
    let s2 = sh.clone();
    let mut drain = tokio::spawn(async move {
        let mut r = BufReader::with_capacity(CHUNK, stdout);
        let mut line = Vec::new();
        // An unterminated final line is flushed as a record too.
        while let Ok(Some(n)) = read_capped(&mut r, &mut line, MAX_RECORD).await {
            if n > MAX_RECORD {
                // Never buffer past the cap: log the size and the head only.
                let mut rec = format!("{n}\t").into_bytes();
                rec.extend_from_slice(&line);
                let _ = s2.append(Dir::Oversized, &rec);
            } else {
                let _ = s2.append(Dir::Out, &line);
            }
            if line.capacity() > 1 << 20 {
                line = Vec::new(); // don't pin a multi-MiB buffer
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
        let tmp = exit_json_tmp(n);
        let path = exit_json(n);
        if let Err(e) = fs::write(&tmp, format!("{info}\n")).and_then(|_| fs::rename(&tmp, path)) {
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
    // Dropping the pipe releases the foreground parent.
    let mut w = ready.take().ok_or("ready pipe")?;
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

fn stdin_writer(sh: Arc<Shared>, mut w: ChildStdin) -> StdinTx {
    let (tx, mut rx) = mpsc::unbounded_channel::<(Vec<u8>, oneshot::Sender<io::Result<u64>>)>();
    tokio::spawn(async move {
        // Ends, closing the pipe, when every sender is dropped (close_stdin).
        while let Some((line, done)) = rx.recv().await {
            // Logged before the write, so the input always precedes any
            // output it causes. A line that is logged but then fails to write
            // means the child is gone.
            let r = match sh.append(Dir::In, &line) {
                Ok(Some(seq)) => {
                    let mut framed = line;
                    framed.push(b'\n');
                    w.write_all(&framed).await.map(|()| seq)
                }
                Ok(None) => Err(io::Error::new(io::ErrorKind::BrokenPipe, "child exited")),
                Err(e) => Err(e),
            };
            let failed = r.is_err();
            let _ = done.send(r);
            if failed {
                break;
            }
        }
    });
    tx
}

async fn accept_loop(sh: Arc<Shared>, l: UnixListener, uid: u32) {
    loop {
        let s = match l.accept().await {
            Ok((s, _)) => s,
            Err(e) => {
                // e.g. EMFILE: back off instead of spinning.
                sh.diag(&format!("accept: {e}"));
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        // SO_PEERCRED on Linux, getpeereid on macOS, both inside tokio.
        match s.peer_cred() {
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

/// Output is multiplexed: log records (`<seq>\t<o|i|t|x>\t<ms>\t<line>`) start
/// with a digit, JSON replies and the exit event start with `{`.
async fn serve(sh: &Shared, s: UnixStream) -> io::Result<()> {
    let (rh, mut wh) = s.into_split();
    let mut rh = BufReader::new(rh);
    let mut rx = sh.bump.subscribe();
    let (mut cursor, mut exit_sent, mut buf) = (None::<u64>, false, Vec::new());
    let mut chunk = vec![0u8; CHUNK];
    loop {
        rx.borrow_and_update();
        if let Some(off) = cursor.as_mut() {
            // Copy whole records [off, size); size is always record-aligned.
            let (size, ex) = {
                let l = sh.log.lock().unwrap();
                (l.size, l.exit.clone())
            };
            while *off < size {
                let k = CHUNK.min((size - *off) as usize);
                sh.reader.read_exact_at(&mut chunk[..k], *off)?;
                wh.write_all(&chunk[..k]).await?;
                *off += k as u64;
            }
            // Exit is sent only once the client has caught up to the final seq.
            if let (Some(e), false) = (ex, exit_sent) {
                exit_sent = true;
                let mut ev = json!({"event": "exit"});
                if let (Some(m), Some(src)) = (ev.as_object_mut(), e.as_object()) {
                    m.extend(src.clone());
                }
                wh.write_all(format!("{ev}\n").as_bytes()).await?;
            }
        }
        // read_until keeps partial input in `buf` if the other branch wins.
        tokio::select! {
            r = rh.read_until(b'\n', &mut buf) => {
                if r? == 0 {
                    return Ok(());
                }
                let req = std::mem::take(&mut buf);
                let (reply, ack) = handle(sh, &req, &mut cursor, &mut exit_sent).await;
                wh.write_all(format!("{reply}\n").as_bytes()).await?;
                if ack {
                    wh.shutdown().await.ok();
                    sh.cleanup_and_exit("exit acknowledged; shutting down");
                }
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
    let Ok(req) = serde_json::from_slice::<ShimRequest>(req) else {
        return (json!({"ok": false, "error": "bad json"}), false);
    };
    let op = req.op().to_owned();
    let fail = |e: String| (json!({"ok": false, "op": op, "error": e}), false);
    let exited = sh.log.lock().unwrap().exit.is_some();
    match req {
        ShimRequest::Read { from: requested } => {
            let located = {
                let l = sh.log.lock().unwrap();
                l.locate(&sh.reader, requested)
                    .map(|(from, off)| (from, off, l.seq))
            };
            match located {
                Ok((from, off, seq)) => {
                    *cursor = Some(off);
                    *exit_sent = false;
                    (
                        json!({"ok": true, "op": op, "from": from, "seq": seq}),
                        false,
                    )
                }
                Err(e) => fail(e.to_string()),
            }
        }
        ShimRequest::Write { line } => {
            let Some(line) = line.filter(|l| !l.contains('\n')) else {
                return fail("line must be a string without LF".into());
            };
            let tx = if exited {
                None
            } else {
                sh.stdin.lock().unwrap().clone()
            };
            let Some(tx) = tx else {
                return fail("stdin closed".into());
            };
            let (done, result) = oneshot::channel();
            if tx.send((line.as_bytes().to_vec(), done)).is_err() {
                return fail("stdin closed".into());
            }
            match result.await {
                Ok(Ok(seq)) => (json!({"ok": true, "op": op, "seq": seq}), false),
                Ok(Err(e)) => {
                    *sh.stdin.lock().unwrap() = None;
                    fail(e.to_string())
                }
                Err(_) => fail("stdin closed".into()),
            }
        }
        ShimRequest::Signal { sig, group } => {
            let Some(sig) = sig.signal() else {
                return fail("unknown signal".into());
            };
            // The pgid stays reserved while any member lives, so a group
            // signal is still safe after the child exits. Known gap: once the
            // whole group is gone the pgid could be reused.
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
        ShimRequest::Status => {
            let l = sh.log.lock().unwrap();
            (
                json!({"ok": true, "op": op, "version": env!("CARGO_PKG_VERSION"),
                    "shimPid": std::process::id(), "childPid": sh.child, "pgid": sh.child,
                    "seq": l.seq, "exit": l.exit}),
                false,
            )
        }
        // A time mark in the log (demid's timers, e.g. a dialog deadline).
        ShimRequest::Tick if exited => fail("child exited".into()),
        ShimRequest::Tick => match sh.append(Dir::Tick, b"") {
            Ok(Some(seq)) => (json!({"ok": true, "op": op, "seq": seq}), false),
            Ok(None) => fail("log stopped".into()),
            Err(e) => fail(e.to_string()),
        },
        ShimRequest::CloseStdin => {
            // Queued writes still go out first; then the pipe closes.
            *sh.stdin.lock().unwrap() = None;
            (json!({"ok": true, "op": op}), false)
        }
        ShimRequest::AckExit if exited => (json!({"ok": true, "op": op}), true),
        ShimRequest::AckExit => fail("child still running".into()),
        ShimRequest::Unknown { op } => (
            json!({"ok": false, "error": format!("unknown op {op}")}),
            false,
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shared(dir: &Path, exited: bool) -> Shared {
        let events = dir.join("events.log");
        let mut log = Log::open(&events).unwrap();
        if exited {
            log.exit = Some(json!({"code": 0}));
        }
        Shared {
            log: Mutex::new(log),
            reader: File::open(events).unwrap(),
            bump: watch::channel(0).0,
            stdin: Mutex::new(None),
            child: 1234,
            client: Mutex::new(None),
            diag: Mutex::new(File::create(dir.join("shim.log")).unwrap()),
            socks: [PathBuf::new(), PathBuf::new()],
        }
    }

    #[tokio::test]
    async fn malformed_and_unknown_requests_keep_legacy_dispatch_replies() {
        let dir = tempfile::tempdir().unwrap();
        let sh = shared(dir.path(), true);
        let (mut cursor, mut exit_sent) = (None, false);

        assert_eq!(
            handle(&sh, b"{not json", &mut cursor, &mut exit_sent).await,
            (json!({"ok": false, "error": "bad json"}), false)
        );
        for request in [b"{}".as_slice(), b"{\"op\":17}", b"[]"] {
            assert_eq!(
                handle(&sh, request, &mut cursor, &mut exit_sent).await,
                (json!({"ok": false, "error": "unknown op "}), false)
            );
        }
        assert_eq!(
            handle(&sh, br#"{"op":"future"}"#, &mut cursor, &mut exit_sent,).await,
            (json!({"ok": false, "error": "unknown op future"}), false)
        );
        assert_eq!(
            handle(
                &sh,
                br#"{"op":"read","from":"bad"}"#,
                &mut cursor,
                &mut exit_sent,
            )
            .await,
            (
                json!({"ok": true, "op": "read", "from": 1, "seq": 0}),
                false
            )
        );
        for request in [
            br#"{"op":"write"}"#.as_slice(),
            br#"{"op":"write","line":17}"#,
            br#"{"op":"write","line":"a\nb"}"#,
        ] {
            assert_eq!(
                handle(&sh, request, &mut cursor, &mut exit_sent).await,
                (
                    json!({"ok": false, "op": "write", "error": "line must be a string without LF"}),
                    false
                )
            );
        }
        assert_eq!(
            handle(
                &sh,
                br#"{"op":"signal","sig":"BOGUS"}"#,
                &mut cursor,
                &mut exit_sent,
            )
            .await,
            (
                json!({"ok": false, "op": "signal", "error": "unknown signal"}),
                false
            )
        );
        assert_eq!(
            handle(
                &sh,
                br#"{"op":"signal","sig":false,"group":"true"}"#,
                &mut cursor,
                &mut exit_sent,
            )
            .await,
            (
                json!({"ok": false, "op": "signal", "error": "child exited"}),
                false
            )
        );
    }
}
