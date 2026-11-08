//! Kitty graphics (DESIGN §12): detect support once at startup, then keep the
//! terminal's images in step with the transcript's placeholder rows. Fails
//! closed: unless the terminal answers the graphics query before its primary
//! device attributes, nothing graphical is ever written.

use std::collections::HashSet;
use std::io::{self, Write};
use std::os::fd::{AsFd, BorrowedFd};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
use demi_render::Kitty;
use demi_render::graphics::{Placement, delete, transmit};
use nix::poll::{PollFd, PollFlags, poll};

// `concat!` needs literals: share the probe's wire identity at compile time.
macro_rules! probe_prefix {
    () => {
        "\x1b_Gi=31"
    };
}
const REPLY_PREFIX: &[u8] = probe_prefix!().as_bytes();

/// kitty's recommended probe: a 1×1 query action (`a=q`: not stored), then
/// DA1. A terminal with the protocol answers the query first; any terminal
/// answers DA1, which ends the wait.
pub(crate) const QUERY: &[u8] =
    concat!(probe_prefix!(), ",s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\\x1b[c").as_bytes();
/// How long to wait for DA1. Terminals answer within a round trip; one that
/// never does leaves graphics off.
pub(crate) const TIMEOUT: Duration = Duration::from_secs(1);

/// Whether to ask at all: only terminals that announce kitty or Ghostty
/// (both draw Unicode placeholders). Without that identification, others
/// (including multiplexers and Termius-style SSH clients) are never queried.
/// Inherited kitty/Ghostty environment variables also count as identification.
pub(crate) fn worth_asking(
    term: Option<&str>,
    term_program: Option<&str>,
    kitty_window: bool,
) -> bool {
    let named = |s: Option<&str>| {
        s.is_some_and(|s| {
            let s = s.to_ascii_lowercase();
            s.contains("kitty") || s.contains("ghostty")
        })
    };
    kitty_window || named(term) || named(term_program)
}

/// Scans terminal replies for the graphics answer and the DA1 that ends them.
#[derive(Default)]
pub(crate) struct Replies {
    buf: Vec<u8>,
    graphics: bool,
    answered: bool,
}

impl Replies {
    /// Feeds bytes read from the terminal; `Some(supported)` once DA1 arrives.
    pub(crate) fn feed(&mut self, bytes: &[u8]) -> Option<bool> {
        self.buf.extend_from_slice(bytes);
        let mut i = 0;
        while i < self.buf.len() {
            let rest = &self.buf[i..];
            if rest.starts_with(b"\x1b_G") {
                // `ESC _ G i=31;OK ESC \`; an error message instead of OK means no.
                let end = find(rest, b"\x1b\\")?;
                if let Some(body) = rest[..end].strip_prefix(REPLY_PREFIX)
                    && matches!(body.first(), Some(b';' | b','))
                {
                    self.answered = true;
                    self.graphics |= body.ends_with(b";OK");
                }
                i += end + 2;
            } else if rest.starts_with(b"\x1b[?") {
                let tail = &rest[3..];
                match tail
                    .iter()
                    .position(|b| !(b.is_ascii_digit() || *b == b';'))
                {
                    Some(n) if tail[n] == b'c' => return Some(self.graphics),
                    Some(n) => i += 3 + n,
                    None => return None,
                }
            } else {
                i += 1;
            }
        }
        None
    }

    fn finish(self, supported: bool) -> (bool, LateReply) {
        let mut late = LateReply {
            enabled: !self.answered,
            ..Default::default()
        };
        // The timeout may split the reply at any byte, including ESC.
        if late.enabled
            && let Some(start) = (0..self.buf.len())
                .find(|&i| self.buf[i] == b'\x1b' && reply_prefix(&self.buf[i..]))
        {
            let tail = &self.buf[start..];
            if find(tail, b"\x1b\\").is_some() {
                // DA1 and the late reply arrived in the same read.
                late.enabled = false;
            } else {
                late.bytes.extend_from_slice(tail);
            }
        }
        // DA1 can be incomplete even when the graphics APC already answered.
        // Its raw prefix is no longer available to crossterm's CSI parser.
        if let Some(start) = self.buf.iter().rposition(|&b| b == b'\x1b') {
            let tail = &self.buf[start..];
            if da1_prefix(tail)
                && !tail.ends_with(b"c")
                && (tail.len() > 1 || late.bytes.len() <= 1)
            {
                late.da1.extend_from_slice(tail);
                late.da1_until = Some(Instant::now() + DA1_GRACE);
            }
        }
        if late.enabled {
            late.apc_until = Some(Instant::now() + APC_GRACE);
        }
        (supported, late)
    }
}

fn da1_prefix(bytes: &[u8]) -> bool {
    const PREFIX: &[u8] = b"\x1b[?";
    if PREFIX.starts_with(bytes) {
        return true;
    }
    bytes.strip_prefix(PREFIX).is_some_and(|tail| {
        tail.strip_suffix(b"c")
            .unwrap_or(tail)
            .iter()
            .all(|b| b.is_ascii_digit() || *b == b';')
    })
}

fn reply_prefix(bytes: &[u8]) -> bool {
    if REPLY_PREFIX.starts_with(bytes) {
        return true;
    }
    bytes.strip_prefix(REPLY_PREFIX).is_some_and(|tail| {
        matches!(tail.first(), Some(b';' | b','))
            && tail.iter().all(|b| matches!(b, 0x20..=0x7e | 0x1b))
    })
}

const APC_GRACE: Duration = Duration::from_secs(5);
const DA1_GRACE: Duration = Duration::from_secs(1);
const KEY_GRACE: Duration = Duration::from_millis(100);
const MAX_PENDING: usize = 4096;

/// Crossterm 0.29 treats APC replies as Alt+_ followed by ordinary keys.
/// Bound an outstanding id=31 reply to 5 s and a retained partial DA1 to 1 s;
/// replay incomplete candidates after 100 ms, even when input stays idle.
/// A DA1 mismatch abandons its prefix: preserve owner input rather than
/// intercept later digits. Interleaved/expired tails can consequently leak;
/// real keys exactly completing a consumed prefix are indistinguishable
/// from a reply. Never flush terminal input (DESIGN §12).
#[derive(Default)]
pub(crate) struct LateReply {
    enabled: bool,
    bytes: Vec<u8>,
    events: Vec<Event>,
    apc_until: Option<Instant>,
    apc_keys_until: Option<Instant>,
    da1: Vec<u8>,
    da1_events: Vec<Event>,
    da1_until: Option<Instant>,
    da1_keys_until: Option<Instant>,
}

fn legacy_bytes(event: &Event) -> Vec<u8> {
    let Event::Key(key) = event else {
        return Vec::new();
    };
    if key.kind != KeyEventKind::Press {
        return Vec::new();
    }
    let mut bytes = Vec::new();
    let modifiers = key.modifiers - KeyModifiers::SHIFT;
    if modifiers == KeyModifiers::ALT {
        bytes.push(b'\x1b');
    }
    match key.code {
        KeyCode::Char(c)
            if c.is_ascii() && (modifiers.is_empty() || modifiers == KeyModifiers::ALT) =>
        {
            bytes.push(c as u8);
        }
        KeyCode::Esc if modifiers.is_empty() => bytes.push(b'\x1b'),
        _ => bytes.clear(),
    }
    bytes
}

impl LateReply {
    fn clear_da1(&mut self) {
        self.da1.clear();
        self.da1_until = None;
        self.da1_keys_until = None;
    }

    /// Even with no further input, never hold possible real keys indefinitely.
    pub(crate) fn expire(&mut self, now: Instant) -> Vec<Event> {
        let mut events = Vec::new();
        if self.apc_until.is_some_and(|end| now >= end)
            || self.apc_keys_until.is_some_and(|end| now >= end)
        {
            self.enabled = false;
            self.bytes.clear();
            self.apc_until = None;
            self.apc_keys_until = None;
            events.append(&mut self.events);
        }
        if self.da1_until.is_some_and(|end| now >= end)
            || self.da1_keys_until.is_some_and(|end| now >= end)
        {
            self.clear_da1();
            events.append(&mut self.da1_events);
        }
        events
    }

    pub(crate) fn feed(&mut self, event: Event) -> Vec<Event> {
        let now = Instant::now();
        let mut events = self.expire(now);
        events.extend(self.da1_event(event, now));
        events
            .into_iter()
            .flat_map(|event| self.apc_event(event))
            .collect()
    }

    fn da1_event(&mut self, event: Event, now: Instant) -> Vec<Event> {
        if self.da1.is_empty() {
            return vec![event];
        }
        let raw = legacy_bytes(&event);
        self.da1.extend_from_slice(&raw);
        if raw.is_empty() || self.da1.len() > MAX_PENDING || !da1_prefix(&self.da1) {
            // Owner input takes priority over an abandoned terminal prefix.
            self.clear_da1();
            let mut events = std::mem::take(&mut self.da1_events);
            events.push(event);
            return events;
        }
        // A lone ESC at the probe boundary could start either reply.
        if self.bytes == b"\x1b" {
            self.bytes.clear();
        }
        self.da1_events.push(event);
        self.da1_keys_until.get_or_insert(now + KEY_GRACE);
        if self.da1.ends_with(b"c") {
            self.clear_da1();
            self.da1_events.clear();
        }
        Vec::new()
    }

    fn apc_event(&mut self, event: Event) -> Vec<Event> {
        if !self.enabled {
            return vec![event];
        }
        if !matches!(event, Event::Key(_)) {
            self.bytes.clear();
            self.apc_keys_until = None;
            let mut events = std::mem::take(&mut self.events);
            events.push(event);
            return events;
        }
        let raw = legacy_bytes(&event);
        if self.bytes.is_empty() && raw != b"\x1b_" {
            return vec![event];
        }
        self.events.push(event);
        self.apc_keys_until
            .get_or_insert(Instant::now() + KEY_GRACE);
        self.bytes.extend_from_slice(&raw);
        if raw.is_empty() || self.bytes.len() > MAX_PENDING || !reply_prefix(&self.bytes) {
            self.bytes.clear();
            self.apc_keys_until = None;
            return std::mem::take(&mut self.events);
        }
        if self.bytes.ends_with(b"\x1b\\") {
            self.enabled = false;
            self.apc_until = None;
            self.apc_keys_until = None;
            self.bytes.clear();
            self.events.clear();
        }
        Vec::new()
    }
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// Sends the query and reads replies from `input` until DA1 or `timeout`.
/// Reading here, before crossterm's reader starts, keeps prompt replies out
/// of key input. The returned filter handles any outstanding late reply.
/// Bytes typed during this startup probe are dropped with its replies.
pub(crate) fn detect(
    input: BorrowedFd<'_>,
    out: &mut impl Write,
    timeout: Duration,
) -> io::Result<(bool, LateReply)> {
    out.write_all(QUERY)?;
    out.flush()?;
    let deadline = Instant::now() + timeout;
    let mut replies = Replies::default();
    let mut buf = [0u8; 512];
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok(replies.finish(false));
        }
        let ms = u16::try_from(left.as_millis().max(1)).unwrap_or(u16::MAX);
        let mut fds = [PollFd::new(input, PollFlags::POLLIN)];
        match poll(&mut fds, ms) {
            Ok(0) | Err(nix::errno::Errno::EINTR) => continue,
            Ok(_) => {}
            Err(e) => return Err(e.into()),
        }
        let n = match nix::unistd::read(input, &mut buf) {
            Ok(n) => n,
            Err(nix::errno::Errno::EINTR | nix::errno::Errno::EAGAIN) => continue,
            Err(e) => return Err(e.into()),
        };
        if n == 0 {
            return Ok(replies.finish(false));
        }
        if let Some(supported) = replies.feed(&buf[..n]) {
            return Ok(replies.finish(supported));
        }
    }
}

/// The cell size in pixels, from the terminal's window size (0 if unknown).
pub(crate) fn kitty_cells() -> Kitty {
    match crossterm::terminal::window_size() {
        Ok(w) if w.columns > 0 && w.rows > 0 => Kitty {
            cell_width: w.width / w.columns,
            cell_height: w.height / w.rows,
        },
        _ => Kitty::default(),
    }
}

/// Startup detection on the real terminal (raw mode is already on).
pub(crate) fn startup() -> (Option<Kitty>, LateReply) {
    use std::io::IsTerminal;
    let term = std::env::var("TERM").ok();
    let program = std::env::var("TERM_PROGRAM").ok();
    let kitty_window = std::env::var_os("KITTY_WINDOW_ID").is_some();
    if !worth_asking(term.as_deref(), program.as_deref(), kitty_window)
        || !io::stdin().is_terminal()
        || !io::stdout().is_terminal()
    {
        return (None, LateReply::default());
    }
    let stdin = io::stdin();
    let (supported, late) = detect(stdin.as_fd(), &mut io::stdout().lock(), TIMEOUT)
        .unwrap_or_else(|_| Replies::default().finish(false));
    // Whatever a confused terminal printed for the query goes before the first frame.
    let _ = crossterm::execute!(
        io::stdout(),
        crossterm::terminal::Clear(crossterm::terminal::ClearType::All)
    );
    (supported.then(kitty_cells), late)
}

/// What the terminal holds: images transmitted since the screen was last
/// entered. The transcript's placeholder rows refer to them by id.
#[derive(Default)]
pub(crate) struct Images {
    sent: HashSet<u32>,
    /// The screen was cleared: delete whatever survived, then send again.
    purge: bool,
}

impl Images {
    /// Transmits the visible images the terminal doesn't have yet, and
    /// deletes those no row of the layout (`live`) refers to any more (a
    /// resize re-fits images under new ids; another agent's transcript has
    /// its own). Call before the rows that use them are flushed.
    pub(crate) fn sync(
        &mut self,
        visible: &[Arc<Placement>],
        live: Option<&HashSet<u32>>,
        out: &mut impl Write,
    ) -> io::Result<()> {
        if std::mem::take(&mut self.purge) {
            for id in self.sent.drain() {
                out.write_all(&delete(id))?;
            }
        }
        if let Some(live) = live {
            let stale: Vec<u32> = self.sent.difference(live).copied().collect();
            for id in stale {
                out.write_all(&delete(id))?;
                self.sent.remove(&id);
            }
        }
        for p in visible {
            if self.sent.insert(p.id) {
                out.write_all(&transmit(p))?;
            }
        }
        Ok(())
    }

    /// The screen was re-entered (attach, `$EDITOR`) or cleared (resize):
    /// kitty may have dropped the images, so the next sync deletes any that
    /// survived and sends the visible ones again.
    pub(crate) fn forget(&mut self) {
        self.purge = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixStream;
    use std::thread;

    #[test]
    fn only_kitty_or_ghostty_terminals_are_asked() {
        assert!(worth_asking(Some("xterm-kitty"), None, false));
        assert!(worth_asking(Some("xterm-ghostty"), None, false));
        assert!(worth_asking(Some("xterm-256color"), Some("ghostty"), false));
        assert!(worth_asking(Some("tmux-256color"), None, true));
        assert!(!worth_asking(Some("xterm-256color"), None, false));
        assert!(!worth_asking(Some("linux"), None, false));
        assert!(!worth_asking(None, Some("WezTerm"), false));
    }

    #[test]
    fn replies_need_ok_before_da1_and_tolerate_split_reads() {
        let mut r = Replies::default();
        assert_eq!(r.feed(b"\x1b_Gi=31;O"), None);
        assert_eq!(r.feed(b"K\x1b\\\x1b[?62;"), None);
        assert_eq!(r.feed(b"22c"), Some(true));

        assert_eq!(Replies::default().feed(b"\x1b[?62;c"), Some(false));
        assert_eq!(
            Replies::default().feed(b"\x1b_Gi=31;EINVAL:bad\x1b\\\x1b[?1;2c"),
            Some(false)
        );
        // Another image's reply doesn't count.
        assert_eq!(
            Replies::default().feed(b"\x1b_Gi=7;OK\x1b\\\x1b[?62c"),
            Some(false)
        );
        // Unrelated input before the answers is skipped.
        assert_eq!(
            Replies::default().feed(b"x\x1b[?1u\x1b_Gi=31;OK\x1b\\\x1b[?65;4c"),
            Some(true)
        );
    }

    #[test]
    fn only_the_exact_probe_id_with_a_field_delimiter_counts_as_an_answer() {
        assert_eq!(QUERY, b"\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\\x1b[c");
        assert!(QUERY.starts_with(REPLY_PREFIX));
        assert_eq!(QUERY[REPLY_PREFIX.len()], b',');
        assert_eq!(
            Replies::default().feed(b"\x1b_Gi=31,p=1;OK\x1b\\\x1b[?62c"),
            Some(true)
        );
        for reply in [
            b"\x1b_Gi=310;OK\x1b\\".as_slice(),
            b"\x1b_Gi=3;OK\x1b\\".as_slice(),
            b"\x1b_Gi=31x;OK\x1b\\".as_slice(),
            b"\x1b_Gi=31\x1b\\".as_slice(),
        ] {
            let mut replies = Replies::default();
            assert_eq!(replies.feed(reply), None);
            assert!(!replies.answered, "{reply:?}");
            assert_eq!(replies.feed(b"\x1b[?62c"), Some(false));
        }
    }

    /// Model crossterm's legacy decoding of APC replies (uppercase carries
    /// Shift; ESC+character becomes Alt+character).
    fn keys(bytes: &[u8]) -> Vec<Event> {
        use crossterm::event::KeyEvent;
        let mut out = Vec::new();
        let mut bytes = bytes.iter().copied();
        while let Some(mut b) = bytes.next() {
            let mut modifiers = KeyModifiers::NONE;
            if b == b'\x1b' {
                match bytes.next() {
                    Some(next) => {
                        b = next;
                        modifiers |= KeyModifiers::ALT;
                    }
                    None => {
                        out.push(Event::Key(KeyEvent::new(KeyCode::Esc, modifiers)));
                        break;
                    }
                }
            }
            if b.is_ascii_uppercase() {
                modifiers |= KeyModifiers::SHIFT;
            }
            out.push(Event::Key(KeyEvent::new(
                KeyCode::Char(b as char),
                modifiers,
            )));
        }
        out
    }

    #[test]
    fn late_replies_are_discarded_without_dropping_real_keys() {
        for reply in [
            &b"\x1b_Gi=31;OK\x1b\\"[..],
            &b"\x1b_Gi=31;EINVAL:bad query\x1b\\"[..],
        ] {
            let mut late = Replies::default().finish(false).1;
            let before = keys(b"iplain=31;OK");
            let after = keys(b"more");
            let input = before
                .iter()
                .cloned()
                .chain(keys(reply))
                .chain(after.clone());
            let actual: Vec<_> = input.flat_map(|e| late.feed(e)).collect();
            assert_eq!(actual, [before, after].concat());
        }
        // Non-key input breaks a candidate and replays its buffered keys.
        for event in [Event::Resize(80, 24), Event::Paste("real paste".into())] {
            let mut late = Replies::default().finish(false).1;
            let candidate = keys(b"\x1b_Gi=31;");
            for key in candidate.iter().cloned() {
                assert!(late.feed(key).is_empty());
            }
            assert_eq!(late.feed(event.clone()), [candidate, vec![event]].concat());
        }
        // Alt+_ that isn't the outstanding reply is genuine input, as is paste.
        let mut late = Replies::default().finish(false).1;
        let mut real = keys(b"\x1b_Git is real");
        real.push(Event::Paste("\x1b_Gi=31;OK\x1b\\".into()));
        real.push(Event::Resize(80, 24));
        let actual: Vec<_> = real.iter().cloned().flat_map(|e| late.feed(e)).collect();
        assert_eq!(actual, real);
    }

    #[test]
    fn a_reply_split_at_any_probe_timeout_byte_stays_out_of_keys() {
        let reply = b"\x1b_Gi=31;OK\x1b\\";
        for split in 0..reply.len() {
            let mut replies = Replies::default();
            assert_eq!(replies.feed(&reply[..split]), None);
            let mut late = replies.finish(false).1;
            let mut input = keys(&reply[split..]);
            input.extend(keys(b"plain"));
            let actual: Vec<_> = input.into_iter().flat_map(|e| late.feed(e)).collect();
            assert_eq!(actual, keys(b"plain"), "split at byte {split}");
        }
    }

    #[test]
    fn split_da1_after_an_answered_apc_is_consumed_within_the_grace() {
        let da1 = b"\x1b[?62;22;52c";
        for answered in [false, true] {
            for split in 1..da1.len() {
                let mut replies = Replies::default();
                if answered {
                    assert_eq!(replies.feed(b"\x1b_Gi=31;OK\x1b\\"), None);
                }
                assert_eq!(replies.feed(&da1[..split]), None);
                let mut late = replies.finish(false).1;
                for event in keys(&da1[split..]) {
                    assert!(
                        late.feed(event).is_empty(),
                        "split {split}, answered {answered}"
                    );
                }
                if !answered {
                    for event in keys(b"\x1b_Gi=31;OK\x1b\\") {
                        assert!(late.feed(event).is_empty());
                    }
                }
                let actual: Vec<_> = keys(b"123plain")
                    .into_iter()
                    .flat_map(|e| late.feed(e))
                    .collect();
                assert_eq!(actual, keys(b"123plain"));
            }
        }
    }

    fn partial_da1() -> LateReply {
        let mut replies = Replies::default();
        assert_eq!(replies.feed(b"\x1b_Gi=31;OK\x1b\\\x1b[?62;"), None);
        replies.finish(false).1
    }

    #[test]
    fn partial_da1_replays_mismatches_and_expires_possible_real_digits() {
        for real in [b"iplain".as_slice(), b"12plain".as_slice()] {
            let mut late = partial_da1();
            let actual: Vec<_> = keys(real).into_iter().flat_map(|e| late.feed(e)).collect();
            assert_eq!(actual, keys(real));
            // Once owner input abandons the prefix, even reply-looking input
            // is preserved. This deliberately favors keys over a late suffix.
            let actual: Vec<_> = keys(b"22;52c")
                .into_iter()
                .flat_map(|e| late.feed(e))
                .collect();
            assert_eq!(actual, keys(b"22;52c"));
        }
        let mut late = partial_da1();
        for event in keys(b"123") {
            assert!(late.feed(event).is_empty());
        }
        assert_eq!(late.expire(Instant::now() + KEY_GRACE), keys(b"123"));
        assert_eq!(late.feed(keys(b"c").remove(0)), keys(b"c"));

        let mut late = partial_da1();
        for event in keys(b"12") {
            assert!(late.feed(event).is_empty());
        }
        let paste = Event::Paste("real".into());
        assert_eq!(
            late.feed(paste.clone()),
            [keys(b"12"), vec![paste]].concat()
        );
        assert_eq!(late.feed(keys(b"c").remove(0)), keys(b"c"));

        let mut late = partial_da1();
        assert!(late.expire(Instant::now() + DA1_GRACE).is_empty());
        let actual: Vec<_> = keys(b"123c")
            .into_iter()
            .flat_map(|e| late.feed(e))
            .collect();
        assert_eq!(actual, keys(b"123c"));
    }

    #[test]
    fn outstanding_apc_filter_and_incomplete_candidates_also_expire() {
        let mut replies = Replies::default();
        assert_eq!(replies.feed(b"\x1b_Gi=31;O"), None);
        let mut late = replies.finish(false).1;
        for event in keys(b"iplain123") {
            assert!(late.feed(event).is_empty());
        }
        assert_eq!(late.expire(Instant::now() + KEY_GRACE), keys(b"iplain123"));

        let mut late = Replies::default().finish(false).1;
        let candidate = keys(b"\x1b_Gi=31;O");
        for event in candidate.iter().cloned() {
            assert!(late.feed(event).is_empty());
        }
        assert_eq!(late.expire(Instant::now() + KEY_GRACE), candidate);
        assert!(!late.enabled);

        let mut late = Replies::default().finish(false).1;
        assert!(late.expire(Instant::now() + APC_GRACE).is_empty());
        assert!(!late.enabled);
        let real = keys(b"123c");
        let actual: Vec<_> = real.iter().cloned().flat_map(|e| late.feed(e)).collect();
        assert_eq!(actual, real);
    }

    #[test]
    fn oversized_apc_and_da1_candidates_replay_keys_at_the_same_limit() {
        let mut late = LateReply {
            enabled: true,
            bytes: [REPLY_PREFIX, b";"].concat(),
            da1: b"\x1b[?".to_vec(),
            ..Default::default()
        };
        late.bytes.resize(MAX_PENDING - 1, b'x');
        late.da1.resize(MAX_PENDING - 1, b'1');
        let apc_key = keys(b"x").remove(0);
        let da1_key = keys(b"1").remove(0);
        let now = Instant::now();
        assert!(late.apc_event(apc_key.clone()).is_empty());
        assert!(late.da1_event(da1_key.clone(), now).is_empty());
        assert_eq!(late.bytes.len(), MAX_PENDING);
        assert_eq!(late.da1.len(), MAX_PENDING);
        assert_eq!(late.apc_event(apc_key.clone()), vec![apc_key; 2]);
        assert_eq!(late.da1_event(da1_key.clone(), now), vec![da1_key; 2]);
        assert!(late.bytes.is_empty());
        assert!(late.da1.is_empty());
    }

    #[test]
    fn da1_before_a_reply_in_one_read_keeps_graphics_off_and_keys_intact() {
        let mut replies = Replies::default();
        assert_eq!(replies.feed(b"\x1b[?62c\x1b_Gi=31;OK\x1b\\"), Some(false));
        let mut late = replies.finish(false).1;
        let real = keys(b"iplain");
        assert_eq!(
            real.iter()
                .cloned()
                .flat_map(|e| late.feed(e))
                .collect::<Vec<_>>(),
            real
        );
    }

    /// A fake terminal on the other end of a socket: reads the query, then
    /// answers with `reply` (or nothing).
    fn responder(reply: &'static [u8]) -> (UnixStream, thread::JoinHandle<Vec<u8>>) {
        let (ours, mut theirs) = UnixStream::pair().unwrap();
        let handle = thread::spawn(move || {
            use std::io::Read;
            let mut got = vec![0u8; QUERY.len()];
            theirs.read_exact(&mut got).unwrap();
            theirs.write_all(reply).unwrap();
            // Keep the socket open past the caller's timeout.
            thread::sleep(Duration::from_millis(400));
            got
        });
        (ours, handle)
    }

    fn run(reply: &'static [u8]) -> (bool, Duration) {
        let (ours, handle) = responder(reply);
        let mut out = ours.try_clone().unwrap();
        let start = Instant::now();
        let (found, _) = detect(ours.as_fd(), &mut out, Duration::from_millis(250)).unwrap();
        let took = start.elapsed();
        assert_eq!(handle.join().unwrap(), QUERY);
        (found, took)
    }

    #[test]
    fn detection_answered_is_on() {
        let (found, took) = run(b"\x1b_Gi=31;OK\x1b\\\x1b[?62;22;52c");
        assert!(found);
        assert!(took < Duration::from_millis(250));
    }

    #[test]
    fn detection_da1_only_is_off_without_waiting() {
        let (found, took) = run(b"\x1b[?62;22c");
        assert!(!found);
        assert!(took < Duration::from_millis(250));
    }

    #[test]
    fn detection_silent_is_off_after_the_timeout() {
        let (found, took) = run(b"");
        assert!(!found);
        assert!(took >= Duration::from_millis(250));
    }

    /// The same through a real PTY in raw mode, and nothing is left unread
    /// for crossterm to turn into keys.
    #[test]
    fn detection_over_a_pty_consumes_the_replies() {
        use nix::pty::openpty;
        use nix::sys::termios::{SetArg, cfmakeraw, tcgetattr, tcsetattr};
        use std::fs::File;
        use std::io::Read;

        let pty = openpty(None, None).unwrap();
        let mut raw = tcgetattr(&pty.slave).unwrap();
        cfmakeraw(&mut raw);
        tcsetattr(&pty.slave, SetArg::TCSANOW, &raw).unwrap();
        let mut master = File::from(pty.master);
        let mut terminal = master.try_clone().unwrap();
        let answer = thread::spawn(move || {
            let mut got = vec![0u8; QUERY.len()];
            terminal.read_exact(&mut got).unwrap();
            terminal
                .write_all(b"\x1b_Gi=31;OK\x1b\\\x1b[?62;4c")
                .unwrap();
            got
        });
        let slave = File::from(pty.slave);
        let mut out = slave.try_clone().unwrap();
        assert!(
            detect(slave.as_fd(), &mut out, Duration::from_secs(5))
                .unwrap()
                .0
        );
        assert_eq!(answer.join().unwrap(), QUERY);
        let mut fds = [PollFd::new(slave.as_fd(), PollFlags::POLLIN)];
        assert_eq!(poll(&mut fds, 50u16).unwrap(), 0, "unread reply bytes");
        drop(master.flush());
    }

    fn placement(id: u32) -> Arc<Placement> {
        let rows = demi_render::graphics::placeholder_rows(id, 1, 1);
        assert_eq!(rows.len(), 1);
        let png = demi_render::graphics::prepare(&demi_render::model::Image {
            mime: "image/png".into(),
            data: "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==".into(),
        })
        .unwrap();
        Arc::new(Placement {
            id,
            cols: 1,
            rows: 1,
            png,
        })
    }

    #[test]
    fn images_are_sent_once_deleted_when_unused_and_resent_after_reentry() {
        let mut images = Images::default();
        let (a, b) = (placement(3), placement(4));
        let mut out = Vec::new();
        images
            .sync(std::slice::from_ref(&a), Some(&[3].into()), &mut out)
            .unwrap();
        assert_eq!(out, transmit(&a));
        out.clear();
        images
            .sync(std::slice::from_ref(&a), Some(&[3].into()), &mut out)
            .unwrap();
        assert!(out.is_empty(), "sent twice");
        // Scrolled away but still in the layout: kept, not resent.
        images.sync(&[], Some(&[3].into()), &mut out).unwrap();
        assert!(out.is_empty());
        // Re-fitted under a new id: the old image is deleted, the new one sent.
        images
            .sync(std::slice::from_ref(&b), Some(&[4].into()), &mut out)
            .unwrap();
        let mut want = delete(3);
        want.extend(transmit(&b));
        assert_eq!(out, want);
        out.clear();
        // Transcript not drawn this frame (narrow tree pane): nothing deleted.
        images.sync(&[], None, &mut out).unwrap();
        assert!(out.is_empty());
        images.forget();
        images
            .sync(std::slice::from_ref(&b), Some(&[4].into()), &mut out)
            .unwrap();
        let mut want = delete(4);
        want.extend(transmit(&b));
        assert_eq!(out, want);
    }
}
