//! Bounded, cancellation-safe pipe I/O for a single launch. Its actor is
//! the journal's only writer, and reduces input before polling its write.

use crate::journal::{Dir, Journal, MAX_RECORD, OVERSIZED_HEAD};
use demi_protocol::ids::RequestId;
use std::collections::VecDeque;
use std::io;
use std::pin::Pin;
use tokio::io::{
    AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader,
};
use tokio::process::Child;
use tokio::time::{Duration, Instant};

const STDERR_MAX: usize = 16 << 10;
const DRAIN_GRACE: Duration = Duration::from_secs(2);
/// Bound both pending bytes and tiny commands. Refuse new work rather than
/// deadlock while an unresponsive harness does not read stdin.
pub(super) const INPUT_BYTES: usize = 16 << 20;
pub(super) const INPUT_LINES: usize = 64;

type Reader = Pin<Box<dyn AsyncRead + Send>>;
type Writer = Pin<Box<dyn AsyncWrite + Send>>;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum WriteTag {
    Answer(String),
    Delivery(String),
    Control(String),
}

/// A frame and its bookkeeping before it enters the journal and pipe queue.
pub(super) struct InputLine {
    pub line: String,
    pub tag: Option<WriteTag>,
    pub prompt: Option<String>,
    pub request: Option<RequestId>,
    pub barrier_after: Option<String>,
}

struct Pending {
    framed: io::Cursor<Vec<u8>>,
    tag: Option<WriteTag>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum InputError {
    Full,
    Closed,
    Invalid,
    TooLarge,
}

impl InputError {
    pub fn message(self) -> &'static str {
        match self {
            Self::Full | Self::TooLarge => "harness input queue is full",
            Self::Closed => "harness stdin is closed",
            Self::Invalid => "invalid or oversized harness command",
        }
    }
}

pub(super) enum PipeEvent {
    Output(io::Result<Option<(Dir, Vec<u8>)>>),
    Stderr(io::Result<usize>),
    Write(io::Result<()>, Option<WriteTag>),
    Reaped(io::Result<std::process::ExitStatus>),
    DrainTimeout,
}

pub(super) struct Stdio {
    pub journal: Journal,
    pub child: Option<Child>,
    pub lifeline: Option<crate::guard::Lifeline>,
    pub reaped: Option<std::process::ExitStatus>,
    pub drain_deadline: Option<Instant>,
    pub wait_failed: bool,
    stdout: Option<BufReader<Reader>>,
    framer: Framer,
    stderr: Option<Reader>,
    stderr_scratch: [u8; 8192],
    pub stderr_tail: VecDeque<u8>,
    stdin: Option<Writer>,
    closing_input: bool,
    /// Accepted frames waiting for pipe capacity. Volatile; never replayed.
    staged: VecDeque<InputLine>,
    staged_waiting: Option<String>,
    pending: VecDeque<Pending>,
    pending_bytes: usize,
}

impl Stdio {
    pub fn new(
        journal: Journal,
        stdin: impl AsyncWrite + Send + 'static,
        stdout: impl AsyncRead + Send + 'static,
        stderr: impl AsyncRead + Send + 'static,
    ) -> Self {
        Self {
            journal,
            child: None,
            lifeline: None,
            reaped: None,
            drain_deadline: None,
            wait_failed: false,
            stdout: Some(BufReader::new(Box::pin(stdout))),
            framer: Framer::default(),
            stderr: Some(Box::pin(stderr)),
            stderr_scratch: [0; 8192],
            stderr_tail: VecDeque::new(),
            stdin: Some(Box::pin(stdin)),
            closing_input: false,
            staged: VecDeque::new(),
            staged_waiting: None,
            pending: VecDeque::new(),
            pending_bytes: 0,
        }
    }

    pub(super) fn accepts_input(&self) -> bool {
        !self.closing_input && self.stdin.is_some() && self.reaped.is_none() && !self.wait_failed
    }

    pub fn validate_input(&self, lines: &[String]) -> std::result::Result<usize, InputError> {
        if !self.accepts_input() {
            return Err(InputError::Closed);
        }
        let mut bytes = 0usize;
        for line in lines {
            if line.len() > MAX_RECORD || line.as_bytes().contains(&b'\n') {
                return Err(InputError::Invalid);
            }
            bytes = bytes
                .checked_add(line.len() + 1)
                .ok_or(InputError::TooLarge)?;
        }
        if lines.len() > INPUT_LINES || bytes > INPUT_BYTES {
            return Err(InputError::TooLarge);
        }
        Ok(bytes)
    }

    fn check_capacity(&self, lines: usize, bytes: usize) -> std::result::Result<(), InputError> {
        if self.pending_bytes + bytes > INPUT_BYTES || self.pending.len() + lines > INPUT_LINES {
            return Err(InputError::Full);
        }
        Ok(())
    }

    pub fn check_input(&self, lines: &[String]) -> std::result::Result<(), InputError> {
        let bytes = self.validate_input(lines)?;
        // A new read behind an admission barrier must also fit alongside
        // every frame already waiting for the pipe.
        let count = lines.len() + self.staged.len();
        if count > INPUT_LINES {
            return Err(InputError::Full);
        }
        let staged_bytes: usize = self.staged.iter().map(|input| input.line.len() + 1).sum();
        self.check_capacity(count, bytes + staged_bytes)
    }

    pub fn stage_input(
        &mut self,
        inputs: impl DoubleEndedIterator<Item = InputLine>,
        completes_preflight: bool,
    ) {
        if completes_preflight && self.staged_waiting.take().is_some() {
            // The slash prompt goes before the tail blocked by its preflight.
            for input in inputs.rev() {
                self.staged.push_front(input);
            }
            self.close_drained_input();
        } else {
            self.staged.extend(inputs);
        }
    }

    /// The actor transfers a previously validated frame synchronously, before
    /// another close or write can observe the slot between the two queues.
    pub fn pop_staged_input(&mut self) -> Option<InputLine> {
        if self.staged_waiting.is_some() || self.stdin.is_none() {
            return None;
        }
        self.check_capacity(1, self.staged.front()?.line.len() + 1)
            .ok()?;
        self.staged.pop_front()
    }

    pub fn push(
        &mut self,
        mut body: Vec<u8>,
        tag: Option<WriteTag>,
        barrier_after: Option<String>,
    ) {
        body.push(b'\n');
        self.pending_bytes += body.len();
        self.pending.push_back(Pending {
            framed: io::Cursor::new(body),
            tag,
        });
        if let Some(id) = barrier_after {
            self.staged_waiting = Some(id);
        }
    }

    pub fn release_staged_barrier_if_done(&mut self, pending: impl FnOnce(&str) -> bool) {
        if self
            .staged_waiting
            .as_deref()
            .is_some_and(|id| !pending(id))
        {
            self.staged_waiting = None;
            self.close_drained_input();
        }
    }

    pub fn staged_barrier(&self) -> Option<&str> {
        self.staged_waiting.as_deref()
    }

    pub fn has_staged_input(&self) -> bool {
        !self.staged.is_empty() || self.staged_waiting.is_some()
    }

    pub fn input_pending(&self) -> bool {
        !self.pending.is_empty() || self.has_staged_input()
    }

    pub fn close_input(&mut self) {
        self.closing_input = true;
        self.close_drained_input();
    }

    fn close_drained_input(&mut self) {
        if self.closing_input && !self.input_pending() {
            self.stdin = None;
        }
    }

    pub fn discard_staged_input(&mut self) -> Vec<WriteTag> {
        self.staged_waiting = None;
        let tags = self
            .staged
            .drain(..)
            .filter_map(|input| input.tag)
            .collect();
        self.close_drained_input();
        tags
    }

    /// Keep tags from the pipe and the actor's not-yet-journaled FIFO separate:
    /// a pipe frame may have been partly written, but a staged frame wasn't.
    pub fn abort_input(&mut self) -> (Vec<WriteTag>, Vec<WriteTag>) {
        self.stdin = None;
        self.pending_bytes = 0;
        let pipe = self.pending.drain(..).filter_map(|p| p.tag).collect();
        (pipe, self.discard_staged_input())
    }

    pub fn stop(&mut self) {
        self.lifeline.take();
    }

    pub fn drains_done(&self) -> bool {
        self.stdout.is_none() && self.stderr.is_none()
    }

    pub fn drop_drains(&mut self) {
        self.stdout = None;
        self.stderr = None;
        self.drain_deadline = None;
    }

    pub async fn next(&mut self) -> PipeEvent {
        tokio::select! {
            status = async { self.child.as_mut().unwrap().wait().await }, if self.child.is_some() => {
                self.child = None;
                self.drain_deadline = Some(Instant::now() + DRAIN_GRACE);
                PipeEvent::Reaped(status)
            }
            frame = async { self.framer.next(self.stdout.as_mut().unwrap()).await }, if self.stdout.is_some() => {
                if !matches!(&frame, Ok(Some(_))) { self.stdout = None; }
                PipeEvent::Output(frame)
            }
            read = async { self.stderr.as_mut().unwrap().read(&mut self.stderr_scratch).await }, if self.stderr.is_some() => {
                match read {
                    Ok(n) if n != 0 => {
                        let discard = (self.stderr_tail.len() + n).saturating_sub(STDERR_MAX);
                        self.stderr_tail.drain(..discard);
                        self.stderr_tail.extend(&self.stderr_scratch[..n]);
                    }
                    _ => self.stderr = None,
                }
                PipeEvent::Stderr(read)
            }
            written = async {
                self.stdin.as_mut().unwrap().write_all_buf(&mut self.pending.front_mut().unwrap().framed).await
            }, if self.stdin.is_some() && !self.pending.is_empty() => {
                let sent = self.pending.pop_front().unwrap();
                self.pending_bytes -= sent.framed.get_ref().len();
                if written.is_err() { self.stdin = None; }
                self.close_drained_input();
                PipeEvent::Write(written, sent.tag)
            }
            () = super::sleep_until(self.drain_deadline) => {
                self.drop_drains();
                PipeEvent::DrainTimeout
            }
        }
    }
}

#[derive(Default)]
struct Framer {
    total: u64,
    body: Vec<u8>,
}

impl Framer {
    /// Match legacy LF-only framing: EOF emits a final non-empty fragment,
    /// CR is data, oversize records retain a bounded prefix, and an LF on
    /// its own is an empty record. Keep framing state across select polls.
    async fn next(
        &mut self,
        reader: &mut (impl AsyncBufRead + Unpin),
    ) -> io::Result<Option<(Dir, Vec<u8>)>> {
        loop {
            let chunk = reader.fill_buf().await?;
            if chunk.is_empty() {
                return Ok((self.total > 0).then(|| self.take()));
            }
            let lf = chunk.iter().position(|&byte| byte == b'\n');
            let len = lf.unwrap_or(chunk.len());
            self.total = self.total.saturating_add(len as u64);
            let keep_to = if self.total > MAX_RECORD as u64 {
                OVERSIZED_HEAD
            } else {
                MAX_RECORD
            };
            self.body.truncate(keep_to);
            self.body
                .extend_from_slice(&chunk[..len.min(keep_to.saturating_sub(self.body.len()))]);
            reader.consume(len + usize::from(lf.is_some()));
            if lf.is_some() {
                return Ok(Some(self.take()));
            }
        }
    }

    fn take(&mut self) -> (Dir, Vec<u8>) {
        let bytes = std::mem::take(&mut self.total);
        let mut body = std::mem::take(&mut self.body);
        let dir = if bytes > MAX_RECORD as u64 {
            body.shrink_to_fit();
            Dir::Oversized { bytes }
        } else {
            Dir::Out
        };
        (dir, body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn framing_keeps_only_oversize_head_resumes_at_lf_and_logs_eof_fragment() {
        let data = [vec![b'x'; MAX_RECORD + 1], b"\n\nfoo\r\nbar".to_vec()].concat();
        let mut reader = BufReader::new(data.as_slice());
        let mut f = Framer::default();
        assert_eq!(
            f.next(&mut reader).await.unwrap(),
            Some((
                Dir::Oversized {
                    bytes: (MAX_RECORD + 1) as u64
                },
                vec![b'x'; OVERSIZED_HEAD]
            ))
        );
        for expected in [&b""[..], b"foo\r", b"bar"] {
            assert_eq!(
                f.next(&mut reader).await.unwrap(),
                Some((Dir::Out, expected.to_vec()))
            );
        }
        assert!(f.next(&mut reader).await.unwrap().is_none());
    }

    fn empty_stdio() -> (Stdio, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let journal = Journal::create(&dir.path().join("events.log")).unwrap();
        let (stdin, _stdin_reader) = tokio::io::duplex(1);
        let (_stdout_writer, stdout) = tokio::io::duplex(1);
        let (_stderr_writer, stderr) = tokio::io::duplex(1);
        (Stdio::new(journal, stdin, stdout, stderr), dir)
    }

    fn stage_one(pipes: &mut Stdio, line: &str, tag: Option<WriteTag>) {
        pipes.stage_input(
            std::iter::once(InputLine {
                line: line.into(),
                tag,
                prompt: None,
                request: None,
                barrier_after: None,
            }),
            false,
        );
    }

    #[tokio::test]
    async fn staging_does_not_expand_pipe_line_or_byte_limits() {
        let (mut lines, _lines_dir) = empty_stdio();
        for i in 0..INPUT_LINES {
            let line = format!("line-{i}");
            lines.check_input(std::slice::from_ref(&line)).unwrap();
            lines.push(line.into_bytes(), None, None);
        }
        stage_one(&mut lines, "line beyond limit", None);
        assert!(lines.pop_staged_input().is_none());
        assert_eq!(lines.pending.len(), INPUT_LINES);
        assert!(lines.has_staged_input());

        let (mut bytes, _bytes_dir) = empty_stdio();
        let line = "x".repeat(INPUT_BYTES / 2 - 1);
        let batch = vec![line.clone(), line];
        bytes.check_input(&batch).unwrap();
        for line in batch {
            bytes.push(line.into_bytes(), None, None);
        }
        stage_one(&mut bytes, "x", None);
        assert!(bytes.pop_staged_input().is_none());
        assert_eq!(bytes.pending_bytes, INPUT_BYTES);
        assert!(bytes.has_staged_input());
    }

    #[tokio::test]
    async fn partial_write_resumes_or_aborts_without_losing_tag_ownership() {
        for broken in [false, true] {
            let (mut pipes, _dir) = empty_stdio();
            let (input, mut receiver) = tokio::io::duplex(3);
            pipes.stdin = Some(Box::pin(input));
            pipes.drop_drains();
            stage_one(&mut pipes, "abcde", Some(WriteTag::Answer("id".into())));
            if broken {
                stage_one(
                    &mut pipes,
                    "preflight",
                    Some(WriteTag::Control("probe".into())),
                );
                stage_one(
                    &mut pipes,
                    "waiting on preflight",
                    Some(WriteTag::Control("tail".into())),
                );
            }
            pipes.close_input();
            let batch = &["new input".to_owned()];
            assert_eq!(pipes.validate_input(batch), Err(InputError::Closed));
            assert_eq!(pipes.check_input(batch), Err(InputError::Closed));
            let input = pipes.pop_staged_input().unwrap();
            pipes.push(input.line.into_bytes(), input.tag, None);
            if broken {
                let probe = pipes.pop_staged_input().unwrap();
                pipes.push(probe.line.into_bytes(), probe.tag, Some("probe".into()));
                assert!(pipes.pop_staged_input().is_none());
            }

            tokio::select! {
                biased;
                _ = pipes.next() => panic!("the whole frame did not fit"),
                () = std::future::ready(()) => {}
            }
            assert_eq!(pipes.pending_bytes, if broken { 16 } else { 6 });
            assert_eq!(pipes.pending[0].framed.position(), 3);
            if broken {
                drop(receiver);
                assert!(matches!(pipes.next().await,
                    PipeEvent::Write(Err(error), Some(WriteTag::Answer(id)))
                    if error.kind() == io::ErrorKind::BrokenPipe && id == "id"
                ));
                assert_eq!(
                    pipes.abort_input(),
                    (
                        vec![WriteTag::Control("probe".into())],
                        vec![WriteTag::Control("tail".into())],
                    )
                );
            } else {
                let mut bytes = Vec::new();
                let (event, n) = tokio::time::timeout(Duration::from_secs(1), async {
                    tokio::join!(pipes.next(), receiver.read_to_end(&mut bytes))
                })
                .await
                .unwrap();
                assert_eq!(n.unwrap(), 6);
                assert_eq!(bytes, b"abcde\n");
                assert!(
                    matches!(event, PipeEvent::Write(Ok(()), Some(WriteTag::Answer(id))) if id == "id")
                );
            }
            assert!(!pipes.input_pending());
            assert_eq!(pipes.pending_bytes, 0);
        }
    }

    #[tokio::test]
    async fn partial_frames_survive_a_cancelled_poll() {
        let (mut writer, reader) = tokio::io::duplex(32);
        let mut reader = BufReader::new(reader);
        let mut f = Framer::default();
        writer.write_all(b"partial").await.unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(10), f.next(&mut reader))
                .await
                .is_err()
        );
        writer.write_all(b" frame\n").await.unwrap();
        assert_eq!(
            f.next(&mut reader).await.unwrap(),
            Some((Dir::Out, b"partial frame".to_vec()))
        );
    }
}
