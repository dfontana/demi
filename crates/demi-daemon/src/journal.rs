//! The ordered, two-way launch journal. Legacy launch logs use the same format.

use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use crate::util::now;
use demi_protocol::ids::Timestamp;

pub(crate) const MAX_RECORD: usize = 8 << 20;
pub(crate) const OVERSIZED_HEAD: usize = 1024;
const MAX_ENVELOPE: usize = 128;

/// One sequencer per new launch. An input record is an intent, not a receipt
/// that the entire line reached stdin.
pub(crate) struct Journal {
    file: File,
    seq: u64,
    size: u64,
}

impl Journal {
    pub(crate) fn create(path: &Path) -> io::Result<Self> {
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)?;
        Ok(Self {
            file,
            seq: 0,
            size: 0,
        })
    }

    pub(crate) fn append(&mut self, dir: Dir, body: Vec<u8>) -> io::Result<Record> {
        let seq = self.seq + 1;
        let at = now();
        let tag = match dir {
            Dir::Out => 'o',
            Dir::In => 'i',
            Dir::Tick => 't',
            Dir::Oversized { .. } => 'x',
        };
        let mut header = format!("{seq}\t{tag}\t{}\t", at.0);
        if let Dir::Oversized { bytes } = dir {
            use std::fmt::Write as _;
            let _ = write!(header, "{bytes}\t");
        }
        if let Err(e) = self
            .file
            .write_all(header.as_bytes())
            .and_then(|()| self.file.write_all(&body))
            .and_then(|()| self.file.write_all(b"\n"))
        {
            let _ = self.file.set_len(self.size);
            return Err(e);
        }
        self.seq = seq;
        self.size += (header.len() + body.len() + 1) as u64;
        Ok(Record { seq, dir, at, body })
    }
}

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
    Ok(whole_records(
        BufReader::new(File::open(path)?),
        MAX_RECORD + MAX_ENVELOPE,
    ))
}

fn whole_records(reader: impl BufRead, limit: usize) -> impl Iterator<Item = io::Result<Record>> {
    // skip_until returns a count, not whether it reached LF or EOF. Once
    // EOF is observed, don't read later appends as a new line of this pass.
    let mut reader = reader.chain(io::empty());
    let window = (limit + 1) as u64; // Include the LF at the exact cap.
    let mut buf = Vec::new();
    let mut next = move || -> io::Result<Option<Record>> {
        loop {
            buf.clear();
            let n = reader.by_ref().take(window).read_until(b'\n', &mut buf)?;
            if let Some(body) = buf.strip_suffix(b"\n") {
                if let Some(record) = parse_record(body) {
                    return Ok(Some(record));
                }
            } else if n as u64 == window {
                reader.skip_until(b'\n')?;
            } else {
                return Ok(None); // EOF, including a torn final record.
            }
        }
    };
    let mut done = false;
    std::iter::from_fn(move || {
        if done {
            return None;
        }
        let item = next().transpose();
        done = !matches!(item, Some(Ok(_)));
        item
    })
}

/// Every whole record after `after` in a launch's log file (a torn tail is
/// skipped). Any file-open error continues to mean an empty log here.
#[cfg(test)]
pub fn read_log(path: &Path, after: u64) -> crate::util::Result<Vec<Record>> {
    let Ok(records) = records(path) else {
        return Ok(Vec::new());
    };
    let mut selected = Vec::new();
    for record in records {
        let record = record.map_err(crate::util::ctx("read log"))?;
        if record.seq > after {
            selected.push(record);
        }
    }
    Ok(selected)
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
        let p = dir.path().join(crate::paths::events_log(1));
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
    }

    #[test]
    fn exactly_at_cap_is_kept_and_oversized_windows_resume_at_lf() {
        let bytes = b"1\to\t0\t\xff\r\n2\to\t0\tabc\n3\to\t0\t01234567890123456789\n4\to\t0\tok\n5\to\t0\tt";
        let mut it = whole_records(BufReader::with_capacity(2, &bytes[..]), 8);
        assert_eq!(it.next().unwrap().unwrap().body, b"\xff\r");
        assert_eq!(it.next().unwrap().unwrap().seq, 4);
        assert!(it.next().is_none());
    }

    #[test]
    fn preserves_open_and_read_error_policy() {
        let dir = tempfile::tempdir().unwrap();
        let invalid = std::path::Path::new("\0");
        assert!(records(invalid).is_err());
        assert!(read_log(invalid, 0).unwrap().is_empty());

        let mut directory_records = records(dir.path()).unwrap();
        assert!(directory_records.next().unwrap().is_err());
        assert!(directory_records.next().is_none());

        // Fail after consuming the prefix, while skipping an oversized line.
        let broken = BufReader::new(File::open(dir.path()).unwrap());
        let mut oversized = whole_records(b"too long".as_slice().chain(broken), 3);
        assert!(oversized.next().unwrap().is_err());
        assert!(oversized.next().is_none());
        assert!(
            read_log(dir.path(), 0)
                .unwrap_err()
                .starts_with("read log: ")
        );
    }
}
