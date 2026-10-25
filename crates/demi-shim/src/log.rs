use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, Seek, SeekFrom, Write};
use std::os::unix::fs::OpenOptionsExt;

use serde_json::Value;

use crate::{Res, err};

/// Byte offset of every 256th record is kept in memory.
const INDEX_EVERY: u64 = 256;

/// Which pipe a record came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Dir {
    /// The harness's stdout.
    Out,
    /// A line the shim wrote to the harness's stdin.
    In,
    /// A client-requested time mark with an empty line (`tick`), so time
    /// can pass in the log without harness output.
    Tick,
}

impl Dir {
    fn tag(self) -> char {
        match self {
            Dir::Out => 'o',
            Dir::In => 'i',
            Dir::Tick => 't',
        }
    }
}

/// The per-launch record log, one record per line:
/// `<seq>\t<o|i|t>\t<unix ms>\t<line>`. Both directions share one sequence,
/// so replaying the log reproduces the exact order the shim saw. The file is
/// the buffer: the child is never throttled, and clients copy record-aligned
/// byte ranges from it.
pub(crate) struct Log {
    file: File,
    pub(crate) size: u64,
    pub(crate) seq: u64,
    sparse: Vec<u64>,
    pub(crate) exit: Option<Value>,
    pub(crate) stopped: bool,
}

impl Log {
    /// Opens or creates the log. On a relaunch with the same launch number it
    /// rebuilds the sparse index and truncates a torn tail.
    pub(crate) fn open(path: &str) -> Res<Log> {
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

    /// Appends one record and returns its seq, or `None` once the log is
    /// stopped.
    pub(crate) fn append(&mut self, dir: Dir, at_ms: u64, line: &[u8]) -> io::Result<Option<u64>> {
        if self.stopped {
            return Ok(None);
        }
        let seq = self.seq + 1;
        let mut rec = Vec::with_capacity(line.len() + 40);
        rec.extend_from_slice(format!("{seq}\t{}\t{at_ms}\t", dir.tag()).as_bytes());
        rec.extend_from_slice(line);
        rec.push(b'\n');
        if let Err(e) = self.file.write_all(&rec) {
            // Drop any partial bytes so records stay aligned with `size`.
            let _ = self.file.set_len(self.size);
            return Err(e);
        }
        if self.seq.is_multiple_of(INDEX_EVERY) {
            self.sparse.push(self.size);
        }
        self.seq = seq;
        self.size += rec.len() as u64;
        Ok(Some(seq))
    }

    /// Clamps `from` to `1..=seq+1` and finds its byte offset (sparse index
    /// plus a forward scan through `reader`).
    pub(crate) fn locate(&self, reader: &File, from: u64) -> io::Result<(u64, u64)> {
        let from = from.clamp(1, self.seq + 1);
        if from == self.seq + 1 {
            return Ok((from, self.size));
        }
        let k = (from - 1) / INDEX_EVERY;
        let mut off = self.sparse[k as usize];
        let mut r = BufReader::new(reader.try_clone()?);
        r.seek(SeekFrom::Start(off))?;
        let mut buf = Vec::new();
        for _ in k * INDEX_EVERY + 1..from {
            buf.clear();
            off += r.read_until(b'\n', &mut buf)? as u64;
        }
        Ok((from, off))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn appends_locates_and_repairs_torn_tail() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("events.1.log");
        let p = path.to_str().unwrap();
        let mut log = Log::open(p).unwrap();
        for i in 0..600 {
            let dir = if i % 2 == 0 { Dir::Out } else { Dir::In };
            assert_eq!(
                log.append(dir, 1000 + i, format!("r{i}").as_bytes())
                    .unwrap(),
                Some(i + 1)
            );
        }
        let reader = File::open(&path).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        for from in [1u64, 2, 256, 257, 513, 600] {
            let (seq, off) = log.locate(&reader, from).unwrap();
            assert_eq!(seq, from);
            let dir = if from % 2 == 1 { 'o' } else { 'i' };
            let rec = format!("{from}\t{dir}\t{}\tr{}\n", 999 + from, from - 1);
            assert!(text[off as usize..].starts_with(&rec));
        }
        assert_eq!(log.locate(&reader, 0).unwrap().0, 1);
        assert_eq!(log.locate(&reader, 9999).unwrap(), (601, log.size));

        drop(log);
        fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(b"601\ttorn")
            .unwrap();
        let mut log = Log::open(p).unwrap();
        assert_eq!(log.seq, 600);
        assert_eq!(fs::metadata(&path).unwrap().len(), log.size);
        log.append(Dir::Out, 7, b"next").unwrap();
        assert!(
            fs::read_to_string(&path)
                .unwrap()
                .ends_with("600\ti\t1599\tr599\n601\to\t7\tnext\n")
        );

        log.stopped = true;
        assert_eq!(log.append(Dir::Out, 8, b"late").unwrap(), None);
        assert_eq!(log.seq, 601);
    }
}
