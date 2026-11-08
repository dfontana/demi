//! demid's side of the shim (DESIGN §4): start one, talk to its socket,
//! read its logs, and tell whether it is alive.

use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use demi_protocol::attach::ExitReceipt;
use demi_protocol::ids::Timestamp;
use demi_shim::ShimRequest;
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
    /// A stdout line over the shim's 8 MiB cap, `bytes` long; the body is
    /// only its head.
    Oversized {
        bytes: u64,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Record {
    pub seq: u64,
    pub dir: Dir,
    pub at: Timestamp,
    pub body: Vec<u8>,
}

/// Parses one log line (`<seq>\t<o|i|t|x>\t<ms>\t<line>`, without its LF).
/// An `x` line is `<bytes>\t<head>`.
pub fn parse_record(line: &[u8]) -> Option<Record> {
    let mut f = line.splitn(4, |&b| b == b'\t');
    let num = |b: &[u8]| std::str::from_utf8(b).ok()?.parse::<u64>().ok();
    let seq = num(f.next()?)?;
    let tag = f.next()?;
    let at = Timestamp(num(f.next()?)?);
    let mut body = f.next()?;
    let dir = match tag {
        b"o" => Dir::Out,
        b"i" => Dir::In,
        b"t" => Dir::Tick,
        b"x" => {
            let mut x = body.splitn(2, |&b| b == b'\t');
            let bytes = num(x.next()?)?;
            body = x.next()?;
            Dir::Oversized { bytes }
        }
        _ => return None,
    };
    Some(Record {
        seq,
        dir,
        at,
        body: body.to_vec(),
    })
}

/// Iterates whole, well-formed records from a log file in file order.
/// Malformed records and an unterminated tail are skipped. Opening failures
/// are returned immediately; later read failures are yielded by the iterator.
pub fn records(path: &Path) -> io::Result<impl Iterator<Item = io::Result<Record>>> {
    Ok(RecordIter {
        reader: BufReader::new(File::open(path)?),
        buf: Vec::new(),
        done: false,
    })
}

struct RecordIter {
    reader: BufReader<File>,
    buf: Vec<u8>,
    done: bool,
}

impl Iterator for RecordIter {
    type Item = io::Result<Record>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.done {
            return None;
        }
        loop {
            self.buf.clear();
            match self.reader.read_until(b'\n', &mut self.buf) {
                Ok(0) => {
                    self.done = true;
                    return None;
                }
                Ok(_) => {
                    if self.buf.pop() != Some(b'\n') {
                        self.done = true;
                        return None;
                    }
                    if let Some(record) = parse_record(&self.buf) {
                        return Some(Ok(record));
                    }
                }
                Err(error) => {
                    self.done = true;
                    return Some(Err(error));
                }
            }
        }
    }
}

/// Every whole record after `after` in a launch's log file (a torn tail is
/// skipped). Any file-open error continues to mean an empty log here.
pub fn read_log(path: &Path, after: u64) -> Result<Vec<Record>> {
    let Ok(records) = records(path) else {
        return Ok(Vec::new());
    };
    let mut selected = Vec::new();
    for record in records {
        let record = record.map_err(ctx("read log"))?;
        if record.seq > after {
            selected.push(record);
        }
    }
    Ok(selected)
}

/// Read a receipt, ignoring read and decode errors. Callers decide whether
/// existence or successful decoding matters for lifecycle classification.
pub(crate) fn read_exit(path: &Path) -> Option<ExitReceipt> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str::<ExitReceipt>(&text).ok())
}

/// Whether a live shim holds the agent's lock. The shim keeps the lock for
/// its whole life, including while it lingers after the child exits.
pub fn alive(agent_dir: &Path) -> bool {
    let Ok(f) = OpenOptions::new()
        .write(true)
        .open(agent_dir.join(demi_shim::paths::SHIM_LOCK))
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
    /// Variables removed from the inherited environment before `env`.
    pub unset: &'a [String],
}

/// Starts a shim and waits for its readiness line (blocking).
pub fn spawn(l: &Launch) -> Result<Ready> {
    let (prog, pre) = l.shim.split_first().ok_or("empty shim command")?;
    let mut cmd = Command::new(prog);
    // Never inherit demid's own value for these; `env` sets what the agent has.
    for name in l.unset {
        cmd.env_remove(name);
    }
    let out = cmd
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

    pub async fn request(&mut self, request: ShimRequest) -> Result<()> {
        let mut line = serde_json::to_string(&request).map_err(ctx("shim request"))?;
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
    fn reads_exit_receipts_without_tightening_their_decoding() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("exit.7.json");
        assert!(!path.exists());
        assert!(read_exit(&path).is_none());
        for bytes in [&b"{torn"[..], b"{\"code\":0} trailing", b"\xff"] {
            std::fs::write(&path, bytes).unwrap();
            assert!(path.exists());
            assert!(read_exit(&path).is_none());
        }
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert!(path.exists());
        assert!(
            read_exit(&path).is_none(),
            "an existing but unreadable receipt"
        );
        std::fs::remove_dir(&path).unwrap();

        for wire in [
            r#"{"code":0,"extra":"kept"}"#,
            r#"{"code":"legacy","signal":7}"#,
            r#"{"error":"legacy failure"}"#,
            "null",
            "[1,\"legacy\"]",
            "\"legacy\"",
        ] {
            std::fs::write(&path, wire).unwrap();
            let receipt = read_exit(&path).unwrap();
            assert_eq!(
                receipt.to_value(),
                serde_json::from_str::<Value>(wire).unwrap()
            );
        }
    }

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
        let x = parse_record(b"3\tx\t5\t9000000\t{\"type\"\t").unwrap();
        assert_eq!(x.dir, Dir::Oversized { bytes: 9_000_000 });
        assert_eq!(x.body, b"{\"type\"\t");
        for bad in [
            &b"x\to\t1\ta"[..],
            b"1\tq\t1\ta",
            b"1\to\ta",
            b"1\tx\t1\tnan\ta",
            b"1\tx\t1\t12",
        ] {
            assert_eq!(parse_record(bad), None);
        }
    }

    #[test]
    fn reads_whole_records_and_skips_malformed_and_torn_records() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join(demi_shim::paths::events_log(1));
        std::fs::write(
            &p,
            "3\to\t3\tc\nmalformed\n2\ti\t2\tb\n1\to\t1\ta\n4\to\t4\ttor",
        )
        .unwrap();
        let recs = read_log(&p, 0).unwrap();
        assert_eq!(
            recs.iter().map(|record| record.seq).collect::<Vec<_>>(),
            vec![3, 2, 1]
        );
        assert_eq!(recs[1].dir, Dir::In);
        assert_eq!(
            read_log(&p, 1).unwrap(),
            vec![recs[0].clone(), recs[1].clone()]
        );
        assert_eq!(read_log(&p, 2).unwrap(), vec![recs[0].clone()]);

        let missing = dir.path().join("missing");
        let error = match records(&missing) {
            Err(error) => error,
            Ok(_) => panic!("missing log unexpectedly opened"),
        };
        assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
        assert!(read_log(&missing, 0).unwrap().is_empty());
        assert!(!alive(dir.path()), "no lock file: dead");
    }

    #[test]
    fn preserves_open_and_read_error_policy() {
        let dir = tempfile::tempdir().unwrap();
        let invalid = std::path::Path::new("\0");
        assert!(records(invalid).is_err());
        assert!(read_log(invalid, 0).unwrap().is_empty());

        let mut directory_records = records(dir.path()).unwrap();
        assert!(directory_records.next().unwrap().is_err());
        assert!(
            read_log(dir.path(), 0)
                .unwrap_err()
                .starts_with("read log: ")
        );
    }
}
