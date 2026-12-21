//! OSC 72 drop target. Only the serialized terminal owner calls this codec.
//! A painted target is not consent to read: only an accepted drop starts work.

use std::collections::VecDeque;
use std::io::{self, Write};
use std::num::NonZeroU32;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};
use ratatui::layout::Rect;

const MIME: &str = "text/uri-list";
const MAX_PAYLOAD: usize = 4096;
const MAX_METADATA: usize = 256;
const MAX_MIME_BYTES: usize = 16 * 1024;
const MAX_MIMES: usize = 128;
const MAX_URI_BYTES: usize = 4096;
const MAX_URI_LIST: usize = 64 * 1024;
const MAX_PATH_DEPTH: usize = 128;
const MAX_FILES: usize = 8;
const MAX_FILE: usize = 16 * 1024 * 1024;
const MAX_BATCH: usize = 32 * 1024 * 1024;
const MAX_DATA_FRAMES: usize = 65_536;
pub(super) const PROBE_TIMEOUT: Duration = Duration::from_secs(1);
const MOTION_TIMEOUT: Duration = Duration::from_secs(1);
const DROP_TIMEOUT: Duration = Duration::from_secs(30);
const DECODE: GeneralPurpose = GeneralPurpose::new(
    &base64::alphabet::STANDARD,
    GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
);

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum DropSupport {
    #[default]
    Unchecked,
    Querying,
    Supported,
    Unsupported,
    Unverified,
}

#[derive(Clone, Copy)]
pub(crate) struct Target {
    /// Opaque identity of the exact worker, conversation, draft, authority and cache generation.
    pub binding: u64,
    pub rect: Rect,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Transfer {
    id: NonZeroU32,
    binding: u64,
    deadline: Instant,
}

impl Transfer {
    pub(crate) fn binding(self) -> u64 {
        self.binding
    }

    pub(crate) fn deadline(self) -> Instant {
        self.deadline
    }
}

/// Deliberately excludes filenames, paths and descriptions supplied by the terminal.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DropError {
    Canceled,
    TimedOut,
    Protocol,
    Terminal,
    Limit,
    UnsupportedFile,
    PathOnly,
}

impl std::fmt::Display for DropError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Canceled => "File drop canceled",
            Self::TimedOut => "File drop timed out",
            Self::Protocol => "Invalid terminal file drop",
            Self::Terminal => "Terminal could not send files",
            Self::Limit => "File drop exceeds copy limits",
            Self::UnsupportedFile => "Only regular file URIs supported",
            Self::PathOnly => "Paths only · no files copied",
        })
    }
}

#[derive(Debug)]
pub(crate) struct DropFile {
    pub name: String,
    pub bytes: Vec<u8>,
}

pub(crate) enum DropEvent {
    Started(Transfer),
    Remote {
        transfer: Transfer,
        files: Vec<DropFile>,
    },
    Failed {
        transfer: Transfer,
        reason: DropError,
    },
}

#[derive(Debug)]
struct Entry {
    index: u32,
    name: String,
}

fn uri_list(bytes: &[u8]) -> Result<VecDeque<Entry>, DropError> {
    // Kitty indexes non-comment, nonempty records, separates on either CR or LF,
    // and trims trailing spaces/tabs before indexing. A NUL could make it see
    // fewer records than we do, even if it occurs in a comment.
    if bytes.contains(&0) {
        return Err(DropError::UnsupportedFile);
    }
    let list = std::str::from_utf8(bytes).map_err(|_| DropError::UnsupportedFile)?;
    let mut entries = VecDeque::new();
    for line in list.split(['\r', '\n']) {
        let line = line.trim_end_matches([' ', '\t']);
        if line.starts_with('#') || line.is_empty() {
            continue;
        }
        if entries.len() >= MAX_FILES || line.len() > MAX_URI_BYTES {
            return Err(DropError::Limit);
        }
        entries.push_back(Entry {
            index: (entries.len() + 1) as u32,
            name: file_uri_name(line)?,
        });
    }
    if entries.is_empty() {
        return Err(DropError::UnsupportedFile);
    }
    Ok(entries)
}

fn file_uri_name(uri: &str) -> Result<String, DropError> {
    // Require a local-style file URL. Neither DNS nor an accessible absolute path
    // can establish that a named authority shares the terminal's namespace.
    let (scheme, body) = uri.split_once("://").ok_or(DropError::UnsupportedFile)?;
    let (authority, path) = body.split_once('/').ok_or(DropError::UnsupportedFile)?;
    if scheme != "file" || !(authority.is_empty() || authority.eq_ignore_ascii_case("localhost")) {
        return Err(DropError::UnsupportedFile);
    }
    let mut decoded = Vec::new();
    for (depth, part) in path.split('/').enumerate() {
        if depth >= MAX_PATH_DEPTH {
            return Err(DropError::Limit);
        }
        decoded.clear();
        let mut bytes = part.bytes();
        while let Some(byte) = bytes.next() {
            let value = match byte {
                b'%' => {
                    let hi = hex(bytes.next()).ok_or(DropError::UnsupportedFile)?;
                    let lo = hex(bytes.next()).ok_or(DropError::UnsupportedFile)?;
                    hi * 16 + lo
                }
                // The RFC 3986 pchar set. Delimiters like ? and # must be escaped.
                b'A'..=b'Z'
                | b'a'..=b'z'
                | b'0'..=b'9'
                | b'-'
                | b'.'
                | b'_'
                | b'~'
                | b'!'
                | b'$'
                | b'&'
                | b'\''
                | b'('
                | b')'
                | b'*'
                | b'+'
                | b','
                | b';'
                | b'='
                | b':'
                | b'@' => byte,
                _ => return Err(DropError::UnsupportedFile),
            };
            if matches!(value, b'/' | b'\\') {
                return Err(DropError::UnsupportedFile);
            }
            decoded.push(value);
        }
        let part = std::str::from_utf8(&decoded).map_err(|_| DropError::UnsupportedFile)?;
        if part.is_empty() || matches!(part, "." | "..") || part.chars().any(unsafe_name_char) {
            return Err(DropError::UnsupportedFile);
        }
    }
    String::from_utf8(decoded).map_err(|_| DropError::UnsupportedFile)
}

fn unsafe_name_char(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

fn hex(byte: Option<u8>) -> Option<u8> {
    byte.and_then(|b| (b as char).to_digit(16)).map(|n| n as u8)
}

#[derive(Default)]
struct Meta {
    kind: Option<u8>,
    more: bool,
    id: Option<NonZeroU32>,
    op: Option<i64>,
    x: Option<i64>,
    y: Option<i64>,
    big_x: Option<i64>,
    big_y: Option<i64>,
}

struct Frame<'a> {
    meta: Meta,
    payload: &'a [u8],
}

impl<'a> Frame<'a> {
    fn parse(body: &'a [u8]) -> Option<Self> {
        let body = body.strip_prefix(b"72;")?;
        if body.len() > MAX_METADATA + 1 + MAX_PAYLOAD {
            return None;
        }
        let split_at = body.iter().position(|&b| b == b';').unwrap_or(body.len());
        let (metadata, payload) = body.split_at(split_at);
        let payload = payload.strip_prefix(b";").unwrap_or(payload);
        if metadata.is_empty() || metadata.len() > MAX_METADATA || payload.len() > MAX_PAYLOAD {
            return None;
        }
        let mut meta = Meta::default();
        let mut seen = 0_u8;
        for field in metadata.split(|&b| b == b':') {
            let [key, b'=', value @ ..] = field else {
                return None;
            };
            let index = b"tmioxyXY".iter().position(|k| k == key)?;
            if seen & (1 << index) != 0 {
                return None;
            }
            seen |= 1 << index;
            match key {
                b't' if value.len() == 1 && value[0].is_ascii_alphabetic() => {
                    meta.kind = Some(value[0])
                }
                b'm' => {
                    meta.more = match value {
                        b"0" => false,
                        b"1" => true,
                        _ => return None,
                    }
                }
                b'i' => meta.id = NonZeroU32::new(u32::try_from(decimal(value)?).ok()?),
                b'o' => meta.op = Some(decimal(value)?),
                b'x' => meta.x = Some(decimal(value)?),
                b'y' => meta.y = Some(decimal(value)?),
                b'X' => meta.big_x = Some(decimal(value)?),
                b'Y' => meta.big_y = Some(decimal(value)?),
                _ => return None,
            }
        }
        Some(Self { meta, payload })
    }
}

// Kitty may omit the query payload entirely, or advertise optional
// features as colon-separated key=value pairs (for example T=1).
fn query_features(payload: &[u8]) -> bool {
    payload.is_empty()
        || (payload.iter().all(u8::is_ascii_graphic)
            && payload.split(|&b| b == b':').all(|pair| {
                pair.iter()
                    .position(|&b| b == b'=')
                    .is_some_and(|i| i > 0 && i + 1 < pair.len())
            }))
}

fn decimal(bytes: &[u8]) -> Option<i64> {
    let digits = bytes.strip_prefix(b"-").unwrap_or(bytes);
    if digits.is_empty() || digits.len() > 10 || !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let num = std::str::from_utf8(bytes).ok()?.parse().ok()?;
    (i64::from(i32::MIN)..=i64::from(u32::MAX))
        .contains(&num)
        .then_some(num)
}

fn command(out: &mut impl Write, fields: std::fmt::Arguments<'_>) -> io::Result<()> {
    write!(out, "\x1b]72;{fields}\x1b\\")
}

fn extend(bytes: &mut Vec<u8>, chunk: &[u8], limit: usize) -> Result<(), DropError> {
    let new_len = bytes.len().saturating_add(chunk.len());
    if new_len > limit {
        return Err(DropError::Limit);
    }
    if new_len > bytes.capacity() {
        let cap = new_len.max(bytes.capacity().saturating_mul(2)).min(limit);
        bytes.reserve_exact(cap - bytes.len());
    }
    bytes.extend_from_slice(chunk);
    Ok(())
}

#[derive(Default)]
struct Stream {
    data: Vec<u8>,
    chained: bool,
    carry: [u8; 3],
    carry_len: usize,
    chunk_x: i64,
    remote: bool,
}

impl Stream {
    fn push(&mut self, chunk: &[u8], more: bool, limit: usize) -> Result<(), DropError> {
        if more && (chunk.is_empty() || chunk.contains(&b'=')) {
            return Err(DropError::Protocol);
        }
        let mut encoded = [0_u8; MAX_PAYLOAD + 3];
        let len = self.carry_len + chunk.len();
        encoded[..self.carry_len].copy_from_slice(&self.carry[..self.carry_len]);
        encoded[self.carry_len..len].copy_from_slice(chunk);
        let processed = if more { len / 4 * 4 } else { len };
        let mut decoded = [0_u8; (MAX_PAYLOAD + 3).div_ceil(4) * 3];
        let used = DECODE
            .decode_slice(&encoded[..processed], &mut decoded)
            .map_err(|_| DropError::Protocol)?;
        extend(&mut self.data, &decoded[..used], limit)?;
        self.carry_len = len - processed;
        self.carry[..self.carry_len].copy_from_slice(&encoded[processed..len]);
        self.chained = more;
        Ok(())
    }
}

struct Motion {
    dropped: bool,
    x: i64,
    y: i64,
    op: i64,
    deadline: Instant,
    mimes: Vec<u8>,
}

#[derive(Default)]
struct Hover {
    offered: bool,
    accepted: bool,
}

/// Current operation, or awaiting cache commit when `data` is empty.
struct Active {
    transfer: Transfer,
    data: Option<Data>,
    bytes: usize,
}

struct Data {
    mime: u32,
    entry: Option<Entry>,
    queued: VecDeque<Entry>,
    stream: Stream,
    files: Vec<DropFile>,
    frames: usize,
}

impl Data {
    fn request(&self, out: &mut impl Write, id: NonZeroU32) -> io::Result<()> {
        let mime = self.mime;
        if let Some(entry) = &self.entry {
            command(out, format_args!("t=r:i={id}:x={mime}:y={}", entry.index))
        } else {
            command(out, format_args!("t=r:i={id}:x={mime}"))
        }
    }

    fn receive(&mut self, frame: Frame<'_>, remaining: usize) -> Result<bool, DropError> {
        self.frames += 1;
        if self.frames > MAX_DATA_FRAMES {
            return Err(DropError::Limit);
        }
        let Frame { meta, payload } = frame;
        let x = i64::from(self.mime);
        let y = self.entry.as_ref().map_or(0, |e| i64::from(e.index));
        let matches =
            |value: Option<i64>, expected| value.map_or(self.stream.chained, |v| v == expected);
        if !matches(meta.x, x)
            || (y > 0 && !matches(meta.y, y))
            || (y == 0 && meta.y.unwrap_or(0) != 0)
            || meta.big_y.unwrap_or(0) != 0
            || meta.op.unwrap_or(0) != 0
        {
            return Err(DropError::Protocol);
        }
        match meta.kind {
            Some(b'R') => return Err(DropError::Terminal),
            Some(b'r') => (),
            None if self.stream.chained => (),
            _ => return Err(DropError::Protocol),
        }
        if self.stream.chained {
            if meta.big_x.is_some_and(|x| x != self.stream.chunk_x) {
                return Err(DropError::Protocol);
            }
        } else {
            self.stream.chunk_x = meta.big_x.unwrap_or(0);
        }
        match self.stream.chunk_x {
            0 => (),
            1 if y == 0 => self.stream.remote = true,
            _ if y > 0 => return Err(DropError::UnsupportedFile),
            _ => return Err(DropError::Protocol),
        }
        let limit = if y > 0 {
            MAX_FILE.min(remaining)
        } else {
            MAX_URI_LIST
        };
        self.stream.push(payload, meta.more, limit)?;
        Ok(payload.is_empty() && !meta.more)
    }
}

#[derive(Default)]
pub(crate) struct DropTarget {
    support: DropSupport,
    probe: Option<(NonZeroU32, Instant)>,
    machine_id: Option<String>,
    target: Option<Target>,
    arm: Option<NonZeroU32>,
    hover: Hover,
    motion: Option<Motion>,
    active: Option<Active>,
}

impl DropTarget {
    /// Configure before probing a newly acquired terminal. OSC 72 requires a
    /// mismatch for unknown machine-ID versions; this private version-0 token
    /// elicits terminal-supplied bytes on both locally and remotely attached paths.
    pub(crate) fn set_machine_id(&mut self, id: Option<&str>) -> bool {
        if self.support != DropSupport::Unchecked {
            return false;
        }
        self.machine_id = id
            .filter(|id| {
                id.strip_prefix("0:demi-private-").is_some_and(|nonce| {
                    (1..=64).contains(&nonce.len())
                        && nonce
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
                })
            })
            .map(str::to_owned);
        id.is_none() || self.machine_id.is_some()
    }

    /// Follow with primary DA on the same wire before flushing. The caller must
    /// supply a fresh query ID and call reset before re-probing on handoff.
    pub(crate) fn probe(
        &mut self,
        out: &mut impl Write,
        id: NonZeroU32,
        now: Instant,
    ) -> io::Result<()> {
        if self.support == DropSupport::Unchecked {
            command(out, format_args!("t=q:i={id}"))?;
            self.probe = Some((id, now + PROBE_TIMEOUT));
            self.support = DropSupport::Querying;
        }
        Ok(())
    }

    pub(crate) fn primary_da(&mut self) {
        if self.probe.take().is_some() {
            self.support = DropSupport::Unsupported;
        }
    }

    pub(crate) fn support(&self) -> DropSupport {
        self.support
    }

    pub(crate) fn hovering(&self) -> bool {
        self.hover.accepted
    }

    /// Bytes copied from remote file responses so far (no verified total).
    pub(crate) fn progress(&self) -> Option<(Transfer, usize)> {
        self.active.as_ref().map(|active| {
            let partial = active
                .data
                .as_ref()
                .filter(|data| data.entry.is_some())
                .map_or(0, |data| data.stream.data.len());
            (active.transfer, active.bytes + partial)
        })
    }

    /// Update from the actually painted composer, or suppress the target with None.
    /// Call again after resolution/cancellation to re-arm an eligible composer.
    pub(crate) fn target(
        &mut self,
        out: &mut impl Write,
        next: Option<Target>,
        now: Instant,
    ) -> io::Result<Option<DropEvent>> {
        let next = next.filter(|t| !t.rect.is_empty() && self.machine_id.is_some());
        let same_binding = self
            .target
            .zip(next)
            .is_some_and(|(cur, next)| cur.binding == next.binding);
        let geometry_changed = self
            .target
            .zip(next)
            .is_some_and(|(cur, next)| cur.rect != next.rect);
        self.target = next;
        let event = if same_binding {
            if geometry_changed && self.hover.accepted {
                self.hover.accepted = false;
                Self::hover_reply(out, self.arm.expect("armed hover"), false)?;
            }
            self.tick(out, now)?
        } else {
            self.retire(out, false, DropError::Canceled)?
        };
        if event.is_none() {
            self.arm(out)?;
        }
        Ok(event)
    }

    pub(crate) fn tick(
        &mut self,
        out: &mut impl Write,
        now: Instant,
    ) -> io::Result<Option<DropEvent>> {
        if self.probe.is_some_and(|(_, deadline)| now >= deadline) {
            self.probe = None;
            self.support = DropSupport::Unverified;
        }
        if self
            .active
            .as_ref()
            .is_some_and(|active| now >= active.transfer.deadline)
        {
            return self.retire(out, false, DropError::TimedOut);
        }
        if self
            .motion
            .as_ref()
            .is_some_and(|motion| now >= motion.deadline)
        {
            return self.reject_motion(out);
        }
        Ok(None)
    }

    /// `copied` means the whole batch has committed to the original draft cache.
    /// A stale completion cannot acknowledge a different drop. No ACK is a claim
    /// that the terminal received it, only that we issued the final operation.
    pub(crate) fn resolve(
        &mut self,
        out: &mut impl Write,
        transfer: Transfer,
        copied: bool,
        now: Instant,
    ) -> io::Result<bool> {
        let Some(active) = self
            .active
            .as_ref()
            .filter(|active| active.transfer == transfer)
        else {
            return Ok(false);
        };
        if now >= transfer.deadline {
            self.retire(out, false, DropError::TimedOut)?;
            return Ok(false);
        }
        if copied && active.data.is_some() {
            return Ok(false);
        }
        self.retire(out, copied, DropError::Canceled)?;
        Ok(true)
    }

    pub(crate) fn reset(&mut self, out: &mut impl Write) -> io::Result<()> {
        self.target = None;
        self.probe = None;
        self.support = DropSupport::Unchecked;
        self.machine_id = None;
        self.retire(out, false, DropError::Canceled)?;
        Ok(())
    }

    /// Handle a single complete OSC body, without ESC ] or its terminator.
    pub(crate) fn on_osc(
        &mut self,
        out: &mut impl Write,
        body: &[u8],
        now: Instant,
    ) -> io::Result<Option<DropEvent>> {
        if let Some(event) = self.tick(out, now)? {
            return Ok(Some(event));
        }
        let Some(frame) = Frame::parse(body) else {
            if self.arm.is_some() && (body == b"72" || body.starts_with(b"72;")) {
                // Never skip an ambiguous/corrupt data frame and then accept a
                // later EOF as proof that all bytes arrived.
                if self.active.is_some() {
                    return self.retire(out, false, DropError::Protocol);
                }
                return self.reject_motion(out);
            }
            return Ok(None);
        };
        let meta = &frame.meta;
        if meta.kind == Some(b'q') {
            if self.probe.is_some_and(|(id, _)| meta.id == Some(id))
                && !meta.more
                && [meta.x, meta.y, meta.big_x, meta.big_y, meta.op]
                    .into_iter()
                    .all(|v| v.unwrap_or(0) == 0)
                && query_features(frame.payload)
            {
                self.probe = None;
                self.support = DropSupport::Supported;
                self.arm(out)?;
            }
            return Ok(None);
        }
        let Some(id) = self.arm else {
            return Ok(None);
        };
        if meta.id.is_none() {
            if self.active.is_some() {
                return self.retire(out, false, DropError::Protocol);
            }
            return self.reject_motion(out);
        }
        if meta.id != Some(id) {
            return Ok(None);
        }
        if self.active.is_some() {
            return match meta.kind {
                Some(b'r' | b'R') | None => self.receive(out, frame),
                _ => self.retire(out, false, DropError::Protocol),
            };
        }
        if self.motion.is_some() || matches!(meta.kind, Some(b'm' | b'M')) {
            return self.motion(out, id, frame, now);
        }
        Ok(None)
    }

    fn arm(&mut self, out: &mut impl Write) -> io::Result<()> {
        if self.support != DropSupport::Supported || self.arm.is_some() {
            return Ok(());
        }
        if self.target.is_none() {
            return Ok(());
        }
        let Some(machine) = self.machine_id.as_deref() else {
            return Ok(());
        };
        // Fresh wire ID after each retirement: never allow a late reply from a
        // previous gesture to satisfy the same MIME or URI index of a new one.
        static NEXT: AtomicU32 = AtomicU32::new(1);
        let id = NEXT
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
            .ok()
            .and_then(NonZeroU32::new)
            .ok_or_else(|| io::Error::other("OSC 72 IDs exhausted"))?;
        self.arm = Some(id);
        command(out, format_args!("t=a:i={id};{MIME}"))?;
        command(out, format_args!("t=a:i={id}:x=1;{machine}"))
    }

    fn hover_reply(out: &mut impl Write, id: NonZeroU32, accept: bool) -> io::Result<()> {
        if accept {
            command(out, format_args!("t=m:i={id}:o=1;{MIME}"))
        } else {
            command(out, format_args!("t=m:i={id}:o=0"))
        }
    }

    fn reject_motion(&mut self, out: &mut impl Write) -> io::Result<Option<DropEvent>> {
        if self.motion.as_ref().is_some_and(|motion| motion.dropped) {
            return self.retire(out, false, DropError::Protocol);
        }
        self.motion = None;
        self.hover = Hover::default();
        if let Some(id) = self.arm {
            Self::hover_reply(out, id, false)?;
        }
        Ok(None)
    }

    fn motion(
        &mut self,
        out: &mut impl Write,
        id: NonZeroU32,
        frame: Frame<'_>,
        now: Instant,
    ) -> io::Result<Option<DropEvent>> {
        let Frame { meta, payload } = frame;
        let chain = self.motion.get_or_insert_with(|| Motion {
            dropped: meta.kind == Some(b'M'),
            x: meta.x.unwrap_or(0),
            y: meta.y.unwrap_or(0),
            op: meta.op.unwrap_or(0),
            deadline: now + MOTION_TIMEOUT,
            mimes: Vec::new(),
        });
        let kind = if chain.dropped { b'M' } else { b'm' };
        if meta.kind.is_some_and(|t| t != kind)
            || meta.x.is_some_and(|x| x != chain.x)
            || meta.y.is_some_and(|y| y != chain.y)
            || meta.op.is_some_and(|o| o != chain.op)
            || (meta.more && payload.is_empty())
            || extend(&mut chain.mimes, payload, MAX_MIME_BYTES).is_err()
        {
            return self.reject_motion(out);
        }
        if meta.more {
            return Ok(None);
        }
        let motion = self.motion.take().expect("finished motion");
        let target = self.target.expect("armed target");
        let mime = mime_index(&motion.mimes);
        let inside = u16::try_from(motion.x)
            .ok()
            .zip(u16::try_from(motion.y).ok())
            .is_some_and(|(x, y)| {
                x >= target.rect.left()
                    && x < target.rect.right()
                    && y >= target.rect.top()
                    && y < target.rect.bottom()
            });
        let copy = matches!(motion.op, 1 | 3);
        if !motion.dropped {
            if (motion.x, motion.y) == (-1, -1) || motion.x < 0 || motion.y < 0 || mime.is_err() {
                self.hover = Hover::default();
            } else {
                if !motion.mimes.is_empty() {
                    self.hover.offered = matches!(mime, Ok(Some(_)));
                }
                self.hover.accepted = self.hover.offered && inside && copy;
            }
            Self::hover_reply(out, id, self.hover.accepted)?;
            return Ok(None);
        }
        let Ok(Some(mime)) = mime else {
            return self.refuse_drop(out, id);
        };
        if !self.hover.accepted || !inside || !copy {
            return self.refuse_drop(out, id);
        }
        self.hover = Hover::default();
        let transfer = Transfer {
            id,
            binding: target.binding,
            deadline: now + DROP_TIMEOUT,
        };
        let data = Data {
            mime,
            entry: None,
            queued: VecDeque::new(),
            stream: Stream::default(),
            files: Vec::new(),
            frames: 0,
        };
        self.active = Some(Active {
            transfer,
            data: Some(data),
            bytes: 0,
        });
        self.active
            .as_ref()
            .and_then(|active| active.data.as_ref())
            .expect("started drop")
            .request(out, id)?;
        Ok(Some(DropEvent::Started(transfer)))
    }

    fn refuse_drop(
        &mut self,
        out: &mut impl Write,
        id: NonZeroU32,
    ) -> io::Result<Option<DropEvent>> {
        command(out, format_args!("t=r:i={id}:o=0"))?;
        self.retire(out, false, DropError::Canceled)
    }

    fn receive(&mut self, out: &mut impl Write, frame: Frame<'_>) -> io::Result<Option<DropEvent>> {
        let active = self.active.as_mut().expect("active drop");
        let transfer = active.transfer;
        let Some(data) = active.data.as_mut() else {
            return if frame.meta.kind == Some(b'R') {
                self.retire(out, false, DropError::Terminal)
            } else {
                Ok(None)
            };
        };
        match data.receive(frame, MAX_BATCH - active.bytes) {
            Err(reason) => return self.retire(out, false, reason),
            Ok(false) => return Ok(None),
            Ok(true) => (),
        }
        let stream = std::mem::take(&mut data.stream);
        if let Some(entry) = data.entry.take() {
            active.bytes += stream.data.len();
            data.files.push(DropFile {
                name: entry.name,
                bytes: stream.data,
            });
        } else {
            if !stream.remote {
                return self.retire(out, false, DropError::PathOnly);
            }
            data.queued = match uri_list(&stream.data) {
                Ok(entries) => entries,
                Err(reason) => return self.retire(out, false, reason),
            };
        }
        data.entry = data.queued.pop_front();
        if data.entry.is_some() {
            data.request(out, transfer.id)?;
            Ok(None)
        } else {
            let files = std::mem::take(&mut data.files);
            active.data = None;
            Ok(Some(DropEvent::Remote { transfer, files }))
        }
    }

    fn retire(
        &mut self,
        out: &mut impl Write,
        copied: bool,
        reason: DropError,
    ) -> io::Result<Option<DropEvent>> {
        self.hover = Hover::default();
        let motion_dropped = self.motion.take().is_some_and(|motion| motion.dropped);
        let active = self.active.take();
        if let Some(id) = self.arm.take() {
            if active.is_some() || motion_dropped {
                command(out, format_args!("t=r:i={id}:o={}", u8::from(copied)))?;
            }
            command(out, format_args!("t=A:i={id}"))?;
        }
        Ok(active.filter(|_| !copied).map(|active| DropEvent::Failed {
            transfer: active.transfer,
            reason,
        }))
    }
}

fn mime_index(payload: &[u8]) -> Result<Option<u32>, DropError> {
    let mut result = None;
    for (index, item) in payload
        .split(|&b| b == b' ')
        .filter(|item| !item.is_empty())
        .enumerate()
    {
        if index >= MAX_MIMES || !item.iter().all(u8::is_ascii_graphic) {
            return Err(DropError::Limit);
        }
        // Kitty requires the canonical spellings in its remote-file request.
        // Reject duplicate URI MIME entries rather than guessing the index.
        if item == MIME.as_bytes() && result.replace((index + 1) as u32).is_some() {
            return Err(DropError::Protocol);
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD};

    const MACHINE: &str = "0:demi-private-0123456789abcdef0123456789abcdef";

    struct Peer {
        drop: DropTarget,
        out: Vec<u8>,
        now: Instant,
    }

    impl Peer {
        fn new() -> Self {
            let mut peer = Self {
                drop: DropTarget::default(),
                out: Vec::new(),
                now: Instant::now(),
            };
            assert!(peer.drop.set_machine_id(Some(MACHINE)));
            peer.drop
                .probe(&mut peer.out, NonZeroU32::new(77).unwrap(), peer.now)
                .unwrap();
            peer
        }

        fn target(&mut self, binding: u64) -> Option<DropEvent> {
            self.drop
                .target(
                    &mut self.out,
                    Some(Target {
                        binding,
                        rect: Rect::new(4, 7, 30, 3),
                    }),
                    self.now,
                )
                .unwrap()
        }

        fn armed() -> Self {
            let mut peer = Self::new();
            assert!(peer.target(11).is_none());
            assert_eq!(peer.take_out(), "\x1b]72;t=q:i=77\x1b\\");
            assert!(peer.frame("72;t=q:i=77").is_none());
            let id = peer.id();
            assert_eq!(
                peer.take_out(),
                format!(
                    "\x1b]72;t=a:i={id};text/uri-list\x1b\\\x1b]72;t=a:i={id}:x=1;{MACHINE}\x1b\\"
                )
            );
            assert_eq!(peer.drop.support(), DropSupport::Supported);
            peer
        }

        fn id(&self) -> NonZeroU32 {
            self.drop.arm.unwrap()
        }

        fn frame(&mut self, body: impl AsRef<[u8]>) -> Option<DropEvent> {
            self.drop
                .on_osc(&mut self.out, body.as_ref(), self.now)
                .unwrap()
        }

        fn osc(&mut self, meta: &str, payload: &str) -> Option<DropEvent> {
            self.frame(format!("72;i={}:{};{payload}", self.id(), meta))
        }

        fn take_out(&mut self) -> String {
            String::from_utf8(std::mem::take(&mut self.out)).unwrap()
        }

        fn start(&mut self) -> Transfer {
            let id = self.id();
            assert!(
                self.osc("t=m:x=4:y=7:o=3", "text/plain text/uri-list")
                    .is_none()
            );
            assert!(self.drop.hovering());
            assert_eq!(
                self.take_out(),
                format!("\x1b]72;t=m:i={id}:o=1;text/uri-list\x1b\\")
            );
            // On drop, use the final offered MIME positions, not the hover positions.
            let Some(DropEvent::Started(transfer)) =
                self.osc("t=M:x=5:y=8:o=1", "image/png text/plain text/uri-list ")
            else {
                panic!("expected start")
            };
            assert!(!self.drop.hovering());
            assert_eq!(transfer.binding(), 11);
            assert_eq!(transfer.deadline(), self.now + DROP_TIMEOUT);
            assert_eq!(self.take_out(), format!("\x1b]72;t=r:i={id}:x=3\x1b\\"));
            transfer
        }

        fn urls(&mut self, input: &[u8], remote: bool) -> Option<DropEvent> {
            let marker = if remote { ":X=1" } else { "" };
            let head = format!("t=r:x=3{marker}");
            assert!(self.osc(&head, &STANDARD_NO_PAD.encode(input)).is_none());
            // Kitty's EOF has no payload separator or explicit m=0.
            self.frame(format!("72;{head}:i={}", self.id()))
        }

        fn assert_failure(
            &mut self,
            event: Option<DropEvent>,
            expected: Transfer,
            error: DropError,
        ) {
            assert!(
                matches!(event, Some(DropEvent::Failed { transfer, reason }) if transfer == expected && reason == error)
            );
            let id = expected.id;
            assert_eq!(
                self.take_out(),
                format!("\x1b]72;t=r:i={id}:o=0\x1b\\\x1b]72;t=A:i={id}\x1b\\")
            );
            assert!(self.drop.progress().is_none());
        }
    }

    #[test]
    fn only_fresh_matching_probe_arms_and_unsupported_stays_quiet() {
        let mut peer = Peer::new();
        assert!(peer.target(1).is_none());
        assert!(peer.frame("72;t=q:i=76").is_none());
        assert!(peer.frame("72;t=q:i=77:m=1").is_none());
        assert_eq!(peer.drop.support(), DropSupport::Querying);
        peer.drop.primary_da();
        assert_eq!(peer.drop.support(), DropSupport::Unsupported);
        assert!(peer.frame("72;t=q:i=77").is_none());
        assert!(peer.drop.arm.is_none());
        assert_eq!(peer.take_out(), "\x1b]72;t=q:i=77\x1b\\");

        peer.drop.reset(&mut peer.out).unwrap();
        assert!(!peer.drop.set_machine_id(Some("1:private-machine-id")));
        assert!(!peer.drop.set_machine_id(Some("0:demi-private-\x1b\\evil")));
        assert!(peer.drop.set_machine_id(Some(MACHINE)));
        peer.drop
            .probe(&mut peer.out, NonZeroU32::new(88).unwrap(), peer.now)
            .unwrap();
        peer.now += PROBE_TIMEOUT;
        peer.frame("72;t=q:i=88");
        assert_eq!(peer.drop.support(), DropSupport::Unverified);
        assert_eq!(peer.take_out(), "\x1b]72;t=q:i=88\x1b\\");
    }

    #[test]
    fn hover_copies_only_inside_and_move_never_requests_data() {
        let mut peer = Peer::armed();
        for (meta, payload, allowed) in [
            ("t=m:x=4:y=7:o=2", "text/uri-list", false),
            ("t=m:x=34:y=8:o=1", "", false),
            ("t=m:x=4:y=10:o=3", "", false),
            ("t=m:x=4:y=9:o=3", "", true),
            ("t=m:x=-1:y=-1", "", false),
            ("t=m:x=4:y=8:o=1", "", false),
        ] {
            assert!(peer.osc(meta, payload).is_none());
            assert_eq!(peer.drop.hovering(), allowed);
            assert!(!peer.take_out().contains("t=r"));
        }
        // A drag cannot request data by sending a response or synthetic drop without
        // an accepted hover in this armed target.
        assert!(peer.osc("t=r:x=2:X=1", "YQ").is_none());
        assert!(peer.take_out().is_empty());
        assert!(peer.osc("t=M:x=5:y=8:o=1", "text/uri-list").is_none());
        let out = peer.take_out();
        assert!(out.contains(":o=0"));
        assert!(!out.contains(":x="));
    }

    #[test]
    fn remote_requests_original_indexes_and_acknowledges_only_after_commit() {
        let mut peer = Peer::armed();
        let transfer = peer.start();
        let id = peer.id();
        assert!(
            !peer
                .drop
                .resolve(&mut peer.out, transfer, true, peer.now)
                .unwrap()
        );
        let uris = STANDARD.encode(b"# comment\rfile:///First%20File.jpg\r\n\t\n# ignored\nfile://LOCALHOST/tmp/No%23query%3F.png\n");
        let (one, two) = uris.split_at(13); // deliberately not a base64 quantum boundary
        assert!(peer.osc("t=r:x=3:X=1:m=1", one).is_none());
        assert!(peer.osc("m=0", two).is_none()); // continuation may omit everything except m, i
        assert!(peer.frame(format!("72;t=r:x=3:X=1:i={id}")).is_none());
        assert_eq!(peer.take_out(), format!("\x1b]72;t=r:i={id}:x=3:y=1\x1b\\"));
        assert!(peer.osc("t=r:x=3:y=1:m=0", "AQ").is_none());
        assert!(peer.osc("t=r:x=3:y=1:X=0:Y=0:m=0", "AgM=").is_none());
        assert_eq!(peer.drop.progress(), Some((transfer, 3)));
        assert!(peer.osc("t=r:x=3:y=1:m=0", "").is_none());
        assert_eq!(peer.take_out(), format!("\x1b]72;t=r:i={id}:x=3:y=2\x1b\\"));
        let Some(DropEvent::Remote {
            transfer: reported,
            files,
        }) = peer.osc("t=r:x=3:y=2", "")
        else {
            panic!("expected batch")
        };
        assert_eq!(reported, transfer);
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].name, "First File.jpg");
        assert_eq!(files[0].bytes, [1, 2, 3]);
        assert_eq!(files[1].name, "No#query?.png");
        assert!(files[1].bytes.is_empty());
        assert!(peer.take_out().is_empty());
        assert!(
            peer.drop
                .resolve(&mut peer.out, transfer, true, peer.now)
                .unwrap()
        );
        assert_eq!(
            peer.take_out(),
            format!("\x1b]72;t=r:i={id}:o=1\x1b\\\x1b]72;t=A:i={id}\x1b\\")
        );
        assert!(
            !peer
                .drop
                .resolve(&mut peer.out, transfer, true, peer.now)
                .unwrap()
        );
    }

    #[test]
    fn refuses_path_only_and_never_partially_copies_unsupported_uris() {
        for (payload, remote, error) in [
            (
                &b"file:///any/existing-path"[..],
                false,
                DropError::PathOnly,
            ),
            (
                b"file:///valid\r\nhttp://example.com/b",
                true,
                DropError::UnsupportedFile,
            ),
            (b"file://foreign/path", true, DropError::UnsupportedFile),
            (
                b"# anchor\0\rfile:///valid",
                true,
                DropError::UnsupportedFile,
            ),
            (
                b"file:///valid\nfile:///bad%2fb",
                true,
                DropError::UnsupportedFile,
            ),
        ] {
            let mut peer = Peer::armed();
            let transfer = peer.start();
            let event = peer.urls(payload, remote);
            peer.assert_failure(event, transfer, error);
        }
    }

    #[test]
    fn rejects_wrong_indexes_types_endings_and_corrupt_frames() {
        for (meta, payload, error) in [
            ("t=r:x=2:y=1", "", DropError::Protocol),
            ("t=r:x=3:y=2", "", DropError::Protocol),
            ("t=r:x=3:y=1:X=1", "YWJj", DropError::UnsupportedFile),
            ("t=r:x=3:y=1:X=1234", "", DropError::UnsupportedFile),
            ("t=r:x=3:y=1:Y=1234", "", DropError::Protocol),
            ("t=r:x=3:y=1", "!@", DropError::Protocol),
            ("t=r:x=3:y=1:m=1", "YQ==", DropError::Protocol),
            ("t=r:x=3:y=1:i=999", "", DropError::Protocol),
            ("t=r:x=3:y=1:m=2", "", DropError::Protocol),
            ("t=R:x=3:y=1", "EIO:do not print this", DropError::Terminal),
        ] {
            let mut peer = Peer::armed();
            let transfer = peer.start();
            assert!(peer.urls(b"file:///valid", true).is_none());
            peer.take_out();
            let event = peer.osc(meta, payload);
            peer.assert_failure(event, transfer, error);
        }
        let mut peer = Peer::armed();
        let transfer = peer.start();
        assert!(peer.frame("99;t=r").is_none());
        let event = peer.frame("72;t=r:x=3"); // an active transfer cannot ignore an unscoped data frame
        peer.assert_failure(event, transfer, DropError::Protocol);
    }

    #[test]
    fn cancellation_precedes_disarm_and_stale_wire_data_cannot_be_rebound() {
        let mut peer = Peer::armed();
        let old = peer.id();
        let transfer = peer.start();
        assert!(peer.urls(b"file:///a", true).is_none());
        peer.take_out();
        let event = peer.target(22);
        peer.assert_failure(event, transfer, DropError::Canceled);
        assert!(peer.target(22).is_none());
        assert_ne!(peer.id(), old);
        assert!(
            peer.frame(format!("72;t=M:i={old}:x=6:y=8:o=1;text/uri-list"))
                .is_none()
        );
        assert!(peer.frame(format!("72;t=r:i={old}:x=3:y=1;YQ")).is_none());
        assert!(
            !peer
                .drop
                .resolve(&mut peer.out, transfer, true, peer.now)
                .unwrap()
        );
        assert!(!peer.take_out().contains("t=r"));
    }

    #[test]
    fn deadline_cancels_even_after_data_arrives() {
        let mut peer = Peer::armed();
        let transfer = peer.start();
        assert!(peer.urls(b"file:///a", true).is_none());
        peer.take_out();
        assert!(matches!(
            peer.osc("t=r:x=3:y=1", ""),
            Some(DropEvent::Remote { .. })
        ));
        peer.now = transfer.deadline();
        let event = peer.drop.tick(&mut peer.out, peer.now).unwrap();
        peer.assert_failure(event, transfer, DropError::TimedOut);
    }

    #[test]
    fn bounded_mimes_payload_frames_files_and_uri_records() {
        let mut peer = Peer::armed();
        let transfer = peer.start();
        let oversized = "a".repeat(MAX_PAYLOAD + 1);
        let event = peer.osc("t=r:x=3:m=1", &oversized);
        peer.assert_failure(event, transfer, DropError::Protocol);

        let mut too_many = String::from("file:///a\n").repeat(MAX_FILES);
        too_many.push_str("file:///b");
        assert_eq!(uri_list(too_many.as_bytes()).unwrap_err(), DropError::Limit);
        assert_eq!(
            uri_list(format!("file:///{}", "a".repeat(MAX_URI_BYTES)).as_bytes()).unwrap_err(),
            DropError::Limit
        );
        assert_eq!(
            mime_index("image/png ".repeat(MAX_MIMES + 1).as_bytes()),
            Err(DropError::Limit)
        );
        assert_eq!(
            mime_index(b"text/uri-list text/plain text/uri-list"),
            Err(DropError::Protocol)
        );
        assert_eq!(mime_index(b"text/uri-list-other"), Ok(None));

        let mut peer = Peer::armed();
        let transfer = peer.start();
        assert!(peer.urls(b"file:///a", true).is_none());
        peer.take_out();
        // Model an almost full batch without writing tens of MiB to the test PTY.
        peer.drop.active.as_mut().unwrap().bytes = MAX_BATCH - 1;
        assert!(peer.osc("t=r:x=3:y=1", "YQ").is_none());
        let event = peer.osc("t=r:x=3:y=1", "Yg");
        peer.assert_failure(event, transfer, DropError::Limit);

        let mut peer = Peer::armed();
        let transfer = peer.start();
        assert!(peer.urls(b"file:///a", true).is_none());
        peer.take_out();
        let data = peer.drop.active.as_mut().unwrap().data.as_mut().unwrap();
        data.stream.data.resize(MAX_FILE, 0);
        let event = peer.osc("t=r:x=3:y=1", "YQ");
        peer.assert_failure(event, transfer, DropError::Limit);

        let mut peer = Peer::armed();
        let transfer = peer.start();
        let data = peer.drop.active.as_mut().unwrap().data.as_mut().unwrap();
        data.frames = MAX_DATA_FRAMES;
        let event = peer.osc("t=r:x=3:X=1", "YQ");
        peer.assert_failure(event, transfer, DropError::Limit);
    }

    #[test]
    fn chunked_mime_lists_preserve_metadata_and_expire_incomplete_drop() {
        let mut peer = Peer::armed();
        let id = peer.id();
        assert!(
            peer.osc("t=m:x=4:y=7:o=3:m=1", "text/plain text/uri-")
                .is_none()
        );
        assert!(peer.take_out().is_empty());
        assert!(!peer.drop.hovering());
        assert!(peer.osc("m=0", "list image/png").is_none());
        assert!(peer.drop.hovering());
        peer.take_out();
        assert!(
            peer.osc("t=M:x=4:y=7:o=3:m=1", "text/plain text/uri-")
                .is_none()
        );
        assert!(peer.take_out().is_empty());
        peer.now += MOTION_TIMEOUT;
        assert!(peer.drop.tick(&mut peer.out, peer.now).unwrap().is_none());
        assert_eq!(
            peer.take_out(),
            format!("\x1b]72;t=r:i={id}:o=0\x1b\\\x1b]72;t=A:i={id}\x1b\\")
        );
        assert!(!peer.drop.hovering());
    }

    #[test]
    fn ignores_old_id_but_never_skips_a_truncated_current_stream() {
        let mut peer = Peer::armed();
        let transfer = peer.start();
        assert!(peer.urls(b"file:///a", true).is_none());
        peer.take_out();
        let id = peer.id();
        assert!(peer.osc("t=r:x=3:y=1:m=1", "Y").is_none());
        assert!(
            peer.frame(format!("72;t=r:i={}:x=3:y=1;Yg", id.get() + 1))
                .is_none()
        );
        let event = peer.osc("m=0", ""); // a dangling sextet is never a successful EOF
        peer.assert_failure(event, transfer, DropError::Protocol);

        let mut peer = Peer::armed();
        let transfer = peer.start();
        assert!(peer.urls(b"file:///a", true).is_none());
        peer.take_out();
        assert!(peer.osc("t=r:x=3:y=1", "YQ").is_none());
        let event = peer.frame("72;"); // discarded/incomplete OSC transport indication
        peer.assert_failure(event, transfer, DropError::Protocol);
    }

    #[test]
    fn handoff_cancels_and_forgets_evidence_even_when_a_batch_is_ready() {
        let mut peer = Peer::armed();
        let id = peer.id();
        let transfer = peer.start();
        assert!(peer.urls(b"file:///a", true).is_none());
        peer.take_out();
        assert!(matches!(
            peer.osc("t=r:x=3:y=1", ""),
            Some(DropEvent::Remote { .. })
        ));
        peer.drop.reset(&mut peer.out).unwrap();
        assert_eq!(
            peer.take_out(),
            format!("\x1b]72;t=r:i={id}:o=0\x1b\\\x1b]72;t=A:i={id}\x1b\\")
        );
        assert_eq!(peer.drop.support(), DropSupport::Unchecked);
        assert!(
            !peer
                .drop
                .resolve(&mut peer.out, transfer, true, peer.now)
                .unwrap()
        );
        assert!(peer.frame("72;t=q:i=77").is_none());
        assert!(peer.take_out().is_empty());
    }

    #[test]
    fn file_uri_validation_binds_one_safe_name_to_the_index() {
        for uri in [
            "https://host/a",
            "file:///",
            "file://user@localhost/a",
            "file://127.0.0.1/a",
            "file:///a?b",
            "file:///a#b",
            "file:////a",
            "file:///a/",
            "file:///a//b",
            "file:///a/../b",
            "file:///a/%2E/b",
            "file:///a/%2E%2e/b",
            "file:///a%5Cb",
            "file:///a%ZZb",
            "file:///a%3",
            "file:///a%00b",
            "file:///a%0bb",
            "file:///a%FFb",
            "file:///a%E2%80%AEb",
            "file:///a b",
            " file:///a",
            "FILE:///a",
        ] {
            assert_eq!(file_uri_name(uri), Err(DropError::UnsupportedFile), "{uri}");
        }
        assert_eq!(file_uri_name("file:///a/%E2%99%A5.txt"), Ok("♥.txt".into()));
        assert_eq!(file_uri_name("file:///a/%252Fb"), Ok("%2Fb".into())); // exactly one URL decode
    }
}
