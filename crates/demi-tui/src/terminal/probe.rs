//! One synchronous, query-only exchange for `repair doctor`. No TUI lease,
//! graphics probe, clipboard transaction, drop target, alert feed or badge.
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::num::NonZeroU32;
use std::os::fd::AsFd;
use std::os::unix::fs::OpenOptionsExt;
use std::time::{Duration, Instant};

use nix::errno::Errno;
use nix::fcntl::{FcntlArg::F_GETFL, OFlag, fcntl};
use nix::poll::{PollFd, PollFlags, poll};
use nix::sys::signal::{SigSet, SigmaskHow, Signal};
use nix::sys::stat::fstat;
use nix::sys::termios::{
    LocalFlags, SetArg::TCSANOW, SpecialCharacterIndices, Termios, tcgetattr, tcsetattr,
};
use nix::unistd::{getpgrp, tcgetpgrp, ttyname};

use super::alerts::{Alerts, Support};
use super::clipboard::{ClipboardEngine, ClipboardMode};
use super::drop::{DropSupport, DropTarget};
use super::input::{Decoder, Input};
use super::path::{known_relay, matched_terminal, primary_da};
use super::status::StatusPath;

use super::{alerts, clipboard, drop, status};

#[derive(Debug, PartialEq, Eq)]
pub enum Capability {
    Supported,
    TextWritesOnly,
    Unsupported,
    UnknownMode,
    MissingBody,
    MissingUnfocused,
    MissingStatusFields,
    NotAdvertised,
    TimedOut,
}

/// An absent feature was not queried. A reply describes this path only,
/// not any other client, permissions or actual delivery.
#[derive(Debug, PartialEq, Eq)]
pub enum TerminalProbe {
    NoForegroundTty,
    Dumb,
    Busy,
    Checked {
        clipboard: Option<Capability>,
        drops: Option<Capability>,
        desktop: Option<Capability>,
        status: Capability,
    },
}

/// For the standalone, single-threaded CLI only. Never borrow `/dev/tty`
/// to work around redirection or run concurrently with an input reader.
/// The caller can warn about reading input before any mode change. Its
/// argument indicates whether the terminal path appears direct.
pub fn probe_terminal(before_read: impl FnOnce(bool)) -> io::Result<TerminalProbe> {
    let input = io::stdin();
    let output = io::stdout();
    let group = getpgrp();
    if !matched_terminal()
        || tcgetpgrp(&input) != Ok(group)
        || tcgetpgrp(&output) != Ok(group)
        || !matches!(access(&input)?, OFlag::O_RDONLY | OFlag::O_RDWR)
        || !matches!(access(&output)?, OFlag::O_WRONLY | OFlag::O_RDWR)
    {
        return Ok(TerminalProbe::NoForegroundTty);
    }
    if std::env::var_os("TERM").is_some_and(|term| term.is_empty() || term == "dumb") {
        return Ok(TerminalProbe::Dumb);
    }
    // Never set O_NONBLOCK on a file description shared with the shell.
    let tty = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags((OFlag::O_NONBLOCK | OFlag::O_NOCTTY).bits())
        .open(ttyname(&input)?)?;
    if fstat(&tty)?.st_rdev != fstat(&input)?.st_rdev || tcgetpgrp(&tty) != Ok(group) {
        return Ok(TerminalProbe::NoForegroundTty);
    }
    let original = tcgetattr(&tty)?;
    if !original
        .local_flags
        .contains(LocalFlags::ICANON | LocalFlags::ECHO)
        || readable(&tty, 0)?
    {
        return Ok(TerminalProbe::Busy);
    }
    let direct = !known_relay();
    let mut checks = Checks::default();
    let mut wire = Vec::new();
    before_read(direct);
    let started = Instant::now();
    checks.query(&mut wire, direct, started)?;
    let guard = ModeGuard::enter(&tty, original)?;
    // Check again in noncanonical mode: even an unfinished line of
    // typeahead now makes the tty readable. Never flush pending input.
    let result = if readable(&tty, 0)? {
        Ok(TerminalProbe::Busy)
    } else {
        (&tty).write_all(&wire)?;
        checks.collect(&tty, started)
    };
    guard.restore()?;
    result
}

fn access(fd: &impl AsFd) -> io::Result<OFlag> {
    Ok(OFlag::from_bits_retain(fcntl(fd, F_GETFL)?) & OFlag::O_ACCMODE)
}

struct ModeGuard<'a> {
    tty: &'a File,
    original: Option<Termios>,
    mask: SigSet,
}

impl<'a> ModeGuard<'a> {
    fn enter(tty: &'a File, original: Termios) -> io::Result<Self> {
        let mut mode = original.clone();
        mode.local_flags
            .remove(LocalFlags::ICANON | LocalFlags::ECHO | LocalFlags::ECHONL);
        mode.control_chars[SpecialCharacterIndices::VMIN as usize] = 1;
        mode.control_chars[SpecialCharacterIndices::VTIME as usize] = 0;
        // Leave ISIG alone. Defer interruption/job control for this short
        // exchange; restore the exact mask *after* the original tty mode.
        let mut signals = SigSet::empty();
        for signal in [
            Signal::SIGHUP,
            Signal::SIGINT,
            Signal::SIGQUIT,
            Signal::SIGTERM,
            Signal::SIGTSTP,
            Signal::SIGTTIN,
            Signal::SIGTTOU,
        ] {
            signals.add(signal);
        }
        let guard = Self {
            tty,
            original: Some(original),
            mask: signals.thread_swap_mask(SigmaskHow::SIG_BLOCK)?,
        };
        tcsetattr(tty, TCSANOW, &mode)?;
        Ok(guard)
    }

    fn restore(mut self) -> io::Result<()> {
        if let Some(mode) = &self.original {
            tcsetattr(self.tty, TCSANOW, mode)?;
            self.original = None;
        }
        Ok(())
    }
}

impl Drop for ModeGuard<'_> {
    fn drop(&mut self) {
        if let Some(mode) = &self.original {
            let _ = tcsetattr(self.tty, TCSANOW, mode);
        }
        let _ = self.mask.thread_set_mask();
    }
}

fn readable(tty: &File, millis: u16) -> io::Result<bool> {
    let mut fds = [PollFd::new(tty.as_fd(), PollFlags::POLLIN)];
    Ok(poll(&mut fds, millis)? != 0)
}

#[derive(Default)]
struct Checks {
    clipboard: ClipboardEngine,
    drops: DropTarget,
    desktop: Alerts,
    status: StatusPath,
    da_after: Option<Duration>,
}

impl Checks {
    fn query(&mut self, out: &mut Vec<u8>, direct: bool, now: Instant) -> io::Result<()> {
        self.status.query(out, now)?;
        self.desktop.acquire(out, direct, now)?;
        if direct {
            if let Ok(query) = self.clipboard.query_mode(now, clipboard::MODE_QUERY_WAIT) {
                out.extend(query);
            }
            // This process issues only one query. No target or machine ID
            // is configured, and reply processing has no output channel.
            if let Some(id) = NonZeroU32::new(std::process::id()) {
                self.drops.probe(out, id, now)?;
            }
        }
        out.extend_from_slice(super::path::PRIMARY_DA);
        Ok(())
    }

    // All windows start together. DA1 closes drops and status only; the TUI
    // still accepts a matching alert reply or paste-mode report afterward.
    fn remaining_window(&self) -> Duration {
        let mut wait = Duration::ZERO;
        if self.da_after.is_none() {
            wait = status::QUERY_WAIT.max(drop::PROBE_TIMEOUT);
        }
        if self.desktop.support() == Support::Unverified {
            wait = wait.max(alerts::QUERY_WAIT);
        }
        if self.clipboard.mode() == ClipboardMode::Querying {
            wait = wait.max(clipboard::MODE_QUERY_WAIT);
        }
        wait
    }

    fn collect(&mut self, tty: &File, started: Instant) -> io::Result<TerminalProbe> {
        let mut decoder = Decoder::default();
        let mut bytes = [0; 4096];
        loop {
            let deadline = started + self.remaining_window();
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            if !readable(tty, left.as_millis().max(1) as u16)? {
                continue;
            }
            let len = match nix::unistd::read(tty, &mut bytes) {
                Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
                Ok(len) => len,
                Err(Errno::EAGAIN | Errno::EINTR) => continue,
                Err(error) => return Err(error.into()),
            };
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            decoder.push(&bytes[..len], now);
            while let Some(input) = decoder.next(now) {
                match input {
                    Input::Reply(reply) => {
                        if self.da_after.is_none() && primary_da(&reply) {
                            self.da_after = Some(now.duration_since(started));
                            self.status.primary_da();
                            self.drops.primary_da();
                        }
                        self.clipboard.on_reply(&reply, now);
                    }
                    Input::Osc(body) => {
                        self.status.reply(&body, now);
                        self.desktop.reply(&body, now);
                        self.drops.on_osc(&mut io::sink(), &body, now)?;
                    }
                    _ => {}
                }
            }
        }
        Ok(self.report())
    }

    fn report(&self) -> TerminalProbe {
        use Capability::*;
        let unanswered = |window| {
            if self.da_after.is_some_and(|elapsed| elapsed < window) {
                NotAdvertised
            } else {
                TimedOut
            }
        };
        TerminalProbe::Checked {
            clipboard: match self.clipboard.mode() {
                ClipboardMode::SupportedEnabled | ClipboardMode::SupportedDisabled => {
                    Some(Supported)
                }
                ClipboardMode::Permanent => Some(TextWritesOnly),
                ClipboardMode::Unsupported => Some(Unsupported),
                ClipboardMode::Unknown => Some(UnknownMode),
                ClipboardMode::Querying | ClipboardMode::TimedOut => Some(TimedOut),
                ClipboardMode::Unverified => None,
            },
            drops: match self.drops.support() {
                DropSupport::Unchecked => None,
                DropSupport::Supported => Some(Supported),
                _ => Some(unanswered(drop::PROBE_TIMEOUT)),
            },
            desktop: match self.desktop.support() {
                Support::NotChecked | Support::AmbiguousRoute => None,
                Support::Supported => Some(Supported),
                Support::MissingBody => Some(MissingBody),
                Support::MissingUnfocused => Some(MissingUnfocused),
                Support::Unverified => Some(TimedOut),
            },
            status: match self.status.answer() {
                Some(true) => Supported,
                Some(false) => MissingStatusFields,
                None => unanswered(status::QUERY_WAIT),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn early_io_error_restores_mode_and_signal_mask() {
        let pair = nix::pty::openpty(None, None).unwrap();
        let tty = File::from(pair.slave);
        let original = tcgetattr(&tty).unwrap();
        let mask = SigSet::thread_get_mask().unwrap();
        let fail = || -> io::Result<()> {
            let _guard = ModeGuard::enter(&tty, original.clone())?;
            assert!(
                !tcgetattr(&tty)?
                    .local_flags
                    .intersects(LocalFlags::ICANON | LocalFlags::ECHO)
            );
            Err(io::ErrorKind::BrokenPipe.into())
        };
        assert_eq!(fail().unwrap_err().kind(), io::ErrorKind::BrokenPipe);
        assert_eq!(tcgetattr(&tty).unwrap(), original);
        assert_eq!(SigSet::thread_get_mask().unwrap(), mask);
    }
}
