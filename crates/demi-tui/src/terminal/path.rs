//! The event loop is the sole owner of the attached path. No background
//! reader survives suspension; a prefetched control frame is never handed
//! off to another decoder. Crossterm is used for modes and event types only.
use std::cell::RefCell;
use std::io::{self, IsTerminal, Write};
use std::os::fd::AsFd;
use std::rc::Rc;
use std::time::{Duration, Instant};

use crossterm::event::Event;
use nix::errno::Errno;
use nix::poll::{PollFd, PollFlags, poll};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;

use super::clipboard::{ClipboardEngine, ClipboardMode};
use super::input::{Decoder, Input};

/// Ratatui, image rendering (inside the draw callback) and protocol
/// transactions all write synchronously to this one, non-Send sink.
#[derive(Clone)]
pub(crate) struct Output(Rc<RefCell<io::Stdout>>);

impl Write for Output {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.borrow_mut().write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.borrow_mut().flush()
    }
}

pub(crate) type Screen = Terminal<CrosstermBackend<Output>>;

pub(crate) struct TerminalPath {
    decoder: Decoder,
    output: Output,
    size: Option<(u16, u16)>,
    graphics: Option<GraphicsProbe>,
    generation: u32,
    acquired: bool,
    direct: bool,
    pub(crate) alerts: super::alerts::Alerts,
    pub(crate) status: super::status::StatusPath,
    pub(crate) clipboard: ClipboardEngine,
    pub(crate) drops: super::drop::DropTarget,
}

impl Default for TerminalPath {
    fn default() -> Self {
        Self {
            decoder: Decoder::default(),
            output: Output(Rc::new(RefCell::new(io::stdout()))),
            size: None,
            graphics: None,
            generation: 0,
            acquired: false,
            direct: false,
            alerts: Default::default(),
            status: Default::default(),
            clipboard: ClipboardEngine::new(),
            drops: Default::default(),
        }
    }
}

pub(super) const PRIMARY_DA: &[u8] = b"\x1b[c";

struct GraphicsProbe {
    id: u32,
    deadline: Instant,
    answered: bool,
}

impl GraphicsProbe {
    fn begin(out: &mut impl Write, id: u32, now: Instant) -> io::Result<Self> {
        // A 1×1 query (not stored). DA1 follows all probes so terminals
        // without graphics do not have to wait out the timeout.
        write!(out, "\x1b_Gi={id},s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\")?;
        out.write_all(PRIMARY_DA)?;
        Ok(Self {
            id,
            deadline: now + Duration::from_secs(1),
            answered: false,
        })
    }

    fn apc(&mut self, body: &[u8]) {
        if let Some(rest) = body.strip_prefix(format!("Gi={}", self.id).as_bytes()) {
            self.answered |= matches!(rest.first(), Some(b';' | b',')) && rest.ends_with(b";OK");
        }
    }
}

pub(super) fn primary_da(reply: &[u8]) -> bool {
    reply
        .strip_prefix(b"\x1b[?")
        .and_then(|body| body.strip_suffix(b"c"))
        .is_some_and(|body| {
            body.first().is_some_and(u8::is_ascii_digit)
                && body.iter().all(|b| b.is_ascii_digit() || *b == b';')
        })
}

// A matched PTY is the direct-route contract. A multiplexer's positive
// reply says nothing about how many viewers will see the next transaction.
// In particular ZMX_SESSION alone offers no single-viewer guarantee.
pub(super) fn matched_terminal() -> bool {
    let input = io::stdin();
    let output = io::stdout();
    input.is_terminal()
        && output.is_terminal()
        && matches!(
            (nix::sys::stat::fstat(&input), nix::sys::stat::fstat(&output)),
            (Ok(a), Ok(b)) if a.st_rdev == b.st_rdev
        )
}

pub(super) fn known_relay() -> bool {
    [
        "ZMX_SESSION",
        "TMUX",
        "STY",
        "ZELLIJ_SESSION_NAME",
        "MOSH_CONNECTION",
    ]
    .iter()
    .any(|key| std::env::var_os(key).is_some())
}

impl TerminalPath {
    pub(crate) fn direct(&self) -> bool {
        self.acquired && self.direct
    }

    pub(crate) fn emit(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.output.write_all(bytes)?;
        self.output.flush()
    }

    pub(crate) fn screen(&self) -> io::Result<Screen> {
        Terminal::new(CrosstermBackend::new(self.output.clone()))
    }

    pub(crate) fn output(&self) -> Output {
        self.output.clone()
    }

    pub(crate) fn acquire(&mut self) -> io::Result<()> {
        if self.acquired {
            return Ok(());
        }
        self.acquired = true;
        self.direct = matched_terminal() && !known_relay();
        self.status.query(&mut self.output, Instant::now())?;
        self.alerts
            .acquire(&mut self.output, self.direct, Instant::now())?;
        if self.direct
            && let Ok(query) = self
                .clipboard
                .query_mode(Instant::now(), super::clipboard::MODE_QUERY_WAIT)
        {
            self.output.write_all(&query)?;
        }
        if self.direct
            && let Ok(nonce) = crate::operation_id::new_id()
        {
            let machine = format!("0:demi-private-{nonce}");
            if self.drops.set_machine_id(Some(&machine)) {
                let id = std::num::NonZeroU32::new(self.generation.wrapping_add(1))
                    .unwrap_or(std::num::NonZeroU32::MIN);
                self.drops.probe(&mut self.output, id, Instant::now())?;
            }
        }
        self.size = crossterm::terminal::size().ok();
        let id = self.generation.wrapping_add(31);
        self.generation = self.generation.wrapping_add(1);
        self.graphics = Some(GraphicsProbe::begin(&mut self.output, id, Instant::now())?);
        self.output.flush()
    }

    pub(crate) fn release(&mut self) {
        self.decoder.retire();
        if self.acquired
            && self.clipboard.mode() == ClipboardMode::SupportedEnabled
            && let Ok(bytes) = self.clipboard.set_paste_events(false)
        {
            let _ = self.emit(&bytes);
        }
        let _ = self
            .drops
            .reset(&mut self.output)
            .and_then(|_| self.output.flush());
        self.alerts.release();
        let _ = self.status.release(&mut self.output);
        self.clipboard.reset();
        self.acquired = false;
        self.graphics = None;
    }

    pub(crate) fn apc(&mut self, body: &[u8]) {
        if let Some(probe) = &mut self.graphics {
            probe.apc(body);
        }
    }

    /// Returns true only when this acquisition's graphics answer preceded DA1.
    pub(crate) fn reply(&mut self, reply: &[u8], now: Instant) -> bool {
        if self.direct() {
            self.clipboard.on_reply(reply, now);
        }
        if !primary_da(reply) {
            return false;
        }
        self.drops.primary_da();
        self.status.primary_da();
        self.graphics
            .take()
            .is_some_and(|probe| probe.answered && now < probe.deadline)
    }

    pub(crate) fn waiting_for_control(&self, now: Instant) -> bool {
        self.decoder.waiting_for_control(now)
    }

    pub(crate) fn read(&mut self, wait: Duration) -> io::Result<Option<Input>> {
        let now = Instant::now();
        // Querying the window does not consume input. In particular no
        // crossterm event reader is initialized just for SIGWINCH.
        if let Ok(size) = crossterm::terminal::size()
            && self.size.replace(size) != Some(size)
        {
            return Ok(Some(Input::Event(Event::Resize(size.0, size.1))));
        }
        if let Some(input) = self.decoder.next(now) {
            return Ok(Some(input));
        }
        let wait = self.decoder.wait(now).map_or(wait, |d| wait.min(d));
        let ms = u16::try_from(wait.as_millis().max(1)).unwrap_or(u16::MAX);
        let stdin = io::stdin();
        let fd = stdin.as_fd();
        let mut fds = [PollFd::new(fd, PollFlags::POLLIN)];
        match poll(&mut fds, ms) {
            Ok(0) | Err(Errno::EINTR) => return Ok(self.decoder.next(Instant::now())),
            Err(error) => return Err(error.into()),
            Ok(_) => {}
        }
        let mut bytes = [0; 8192];
        let len = match nix::unistd::read(fd, &mut bytes) {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(len) => len,
            Err(Errno::EINTR | Errno::EAGAIN) => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let now = Instant::now();
        self.decoder.push(&bytes[..len], now);
        Ok(self.decoder.next(now))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn graphics_needs_matching_probe_before_da_and_before_timeout() {
        let now = Instant::now();
        let mut path = TerminalPath::default();
        for (id, answer, delay, expected) in [
            (31, &b"Gi=31;OK"[..], 0, true),
            (32, b"Gi=31;OK", 0, false),
            (33, b"Gi=330;OK", 0, false),
            (34, b"Gi=34;ERROR", 0, false),
            (35, b"Gi=35,p=1;OK", 2, false),
        ] {
            path.graphics = Some(GraphicsProbe::begin(&mut Vec::new(), id, now).unwrap());
            path.apc(answer);
            assert!(!path.reply(b"\x1b[?1u", now));
            assert_eq!(
                path.reply(b"\x1b[?62;22c", now + Duration::from_secs(delay)),
                expected
            );
            assert!(!path.reply(b"\x1b[?62;22c", now));
        }
        path.graphics = Some(GraphicsProbe::begin(&mut Vec::new(), 36, now).unwrap());
        path.apc(b"Gi=36;OK");
        path.release();
        assert!(!path.reply(b"\x1b[?1c", now));
    }
}
