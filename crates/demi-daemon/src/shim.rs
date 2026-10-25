//! demid's side of the shim (DESIGN §4): start one, talk to its socket,
//! read its logs, and tell whether it is alive.

use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use demi_protocol::ids::Timestamp;
use nix::fcntl::{Flock, FlockArg};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
use tokio::net::UnixStream;
use tokio::net::unix::OwnedWriteHalf;
use tokio::sync::mpsc;

use crate::util::{Result, ctx};

/// The pipe a log record came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dir {
    Out,
    In,
    /// A time mark demid asked for; empty body.
    Tick,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Record {
    pub seq: u64,
    pub dir: Dir,
    pub at: Timestamp,
    pub body: Vec<u8>,
}

/// Parses one log line (`<seq>\t<o|i>\t<ms>\t<line>`, without its LF).
pub fn parse_record(line: &[u8]) -> Option<Record> {
    let mut f = line.splitn(4, |&b| b == b'\t');
    let num = |b: &[u8]| std::str::from_utf8(b).ok()?.parse::<u64>().ok();
    let seq = num(f.next()?)?;
    let dir = match f.next()? {
        b"o" => Dir::Out,
        b"i" => Dir::In,
        b"t" => Dir::Tick,
        _ => return None,
    };
    let at = Timestamp(num(f.next()?)?);
    Some(Record {
        seq,
        dir,
        at,
        body: f.next()?.to_vec(),
    })
}

/// Every whole record in a launch's log file (a torn tail is skipped).
pub fn read_log(path: &Path) -> Result<Vec<Record>> {
    let Ok(f) = File::open(path) else {
        return Ok(Vec::new());
    };
    let mut r = BufReader::new(f);
    let (mut out, mut buf) = (Vec::new(), Vec::new());
    loop {
        buf.clear();
        let n = r.read_until(b'\n', &mut buf).map_err(ctx("read log"))?;
        if n == 0 || buf.pop() != Some(b'\n') {
            return Ok(out);
        }
        if let Some(rec) = parse_record(&buf) {
            out.push(rec);
        }
    }
}

/// Whether a live shim holds the agent's lock. The shim keeps the lock for
/// its whole life, including while it lingers after the child exits.
pub fn alive(agent_dir: &Path) -> bool {
    let Ok(f) = OpenOptions::new()
        .write(true)
        .open(agent_dir.join("shim.lock"))
    else {
        return false;
    };
    // Taking the lock means nobody holds it; dropping it releases it again.
    Flock::lock(f, FlockArg::LockExclusiveNonblock).is_err()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ready {
    pub shim_pid: i32,
    pub child_pid: i32,
    pub sock: PathBuf,
}

/// What to run and where. `shim` is the command that starts a shim
/// (`demi shim` in the product), followed by its options and `-- argv`.
pub struct Launch<'a> {
    pub shim: &'a [String],
    pub agent_dir: &'a Path,
    pub id: &'a str,
    pub n: u32,
    pub cwd: &'a Path,
    pub argv: &'a [String],
    pub env: &'a [(String, String)],
}

/// Starts a shim and waits for its readiness line (blocking).
pub fn spawn(l: &Launch) -> Result<Ready> {
    let (prog, pre) = l.shim.split_first().ok_or("empty shim command")?;
    let out = Command::new(prog)
        .args(pre)
        .args(["--dir"])
        .arg(l.agent_dir)
        .args(["--id", l.id, "--launch", &l.n.to_string(), "--"])
        .args(l.argv)
        .current_dir(l.cwd)
        .envs(l.env.iter().map(|(k, v)| (k, v)))
        .stdin(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .map_err(ctx("start shim"))?;
    let text = String::from_utf8_lossy(&out.stdout);
    let mut f = text.split_whitespace();
    if f.next() == Some("ready") {
        let pid = |s: Option<&str>| s.and_then(|s| s.parse().ok());
        if let (Some(shim_pid), Some(child_pid), Some(sock)) =
            (pid(f.next()), pid(f.next()), f.next())
        {
            return Ok(Ready {
                shim_pid,
                child_pid,
                sock: sock.into(),
            });
        }
    }
    Err(format!(
        "shim failed: {}{}",
        text.trim(),
        String::from_utf8_lossy(&out.stderr).trim()
    ))
}

#[derive(Debug, Clone, PartialEq)]
pub enum ShimMsg {
    Record(Record),
    /// A reply to a request, in request order.
    Reply(Value),
    /// The child exited and the client has every record.
    Exit(Value),
    /// The connection ended (the shim exited or evicted us).
    Closed,
}

/// One client connection to a shim.
pub struct ShimConn {
    w: OwnedWriteHalf,
    rx: mpsc::UnboundedReceiver<ShimMsg>,
}

impl ShimConn {
    pub async fn connect(sock: &Path) -> Result<ShimConn> {
        let s = UnixStream::connect(sock)
            .await
            .map_err(ctx("connect shim"))?;
        let (r, w) = s.into_split();
        let (tx, rx) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            let mut r = tokio::io::BufReader::new(r);
            let mut buf = Vec::new();
            loop {
                buf.clear();
                match r.read_until(b'\n', &mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        if buf.pop() != Some(b'\n') {
                            break;
                        }
                        let msg = if buf.first() == Some(&b'{') {
                            match serde_json::from_slice::<Value>(&buf) {
                                Ok(v) if v["event"] == "exit" => ShimMsg::Exit(v),
                                Ok(v) => ShimMsg::Reply(v),
                                Err(_) => continue,
                            }
                        } else {
                            match parse_record(&buf) {
                                Some(rec) => ShimMsg::Record(rec),
                                None => continue,
                            }
                        };
                        if tx.send(msg).is_err() {
                            return;
                        }
                    }
                }
            }
            let _ = tx.send(ShimMsg::Closed);
        });
        Ok(ShimConn { w, rx })
    }

    pub async fn request(&mut self, v: Value) -> Result<()> {
        let mut line = v.to_string();
        line.push('\n');
        self.w
            .write_all(line.as_bytes())
            .await
            .map_err(ctx("shim request"))
    }

    pub async fn recv(&mut self) -> ShimMsg {
        self.rx.recv().await.unwrap_or(ShimMsg::Closed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_records_in_both_directions() {
        assert_eq!(
            parse_record(b"12\ti\t1700\t{\"a\":\"x\ty\"}"),
            Some(Record {
                seq: 12,
                dir: Dir::In,
                at: Timestamp(1700),
                body: b"{\"a\":\"x\ty\"}".to_vec()
            })
        );
        assert_eq!(parse_record(b"1\to\t5\t").unwrap().body, b"");
        for bad in [&b"x\to\t1\ta"[..], b"1\tq\t1\ta", b"1\to\ta"] {
            assert_eq!(parse_record(bad), None);
        }
    }

    #[test]
    fn reads_whole_records_and_skips_a_torn_tail() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("events.1.log");
        std::fs::write(&p, "1\to\t1\ta\n2\ti\t2\tb\n3\to\t3\ttor").unwrap();
        let recs = read_log(&p).unwrap();
        assert_eq!(recs.len(), 2);
        assert_eq!(recs[1].dir, Dir::In);
        assert!(read_log(&dir.path().join("missing")).unwrap().is_empty());
        assert!(!alive(dir.path()), "no lock file: dead");
    }
}
