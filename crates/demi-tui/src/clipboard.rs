//! Copies go two ways. OSC 52 asks the owner's terminal to set its
//! clipboard, which works over SSH and inside zmx. arboard sets a local
//! clipboard (Wayland, X11 or macOS) when one exists. A copy succeeds when
//! either one does. The terminal never confirms OSC 52, so "sent" is the
//! most it can report. Keep arboard alive while the app is open: on X11 the
//! selection owner may need to serve a later paste.
use base64::Engine as _;
use std::io::{self, IsTerminal, Write};

/// The largest base64 payload sent over OSC 52. Some terminals and
/// multiplexers truncate or drop longer sequences; above this, only the local
/// clipboard is tried.
const OSC52_MAX_ENCODED: usize = 1 << 20;

pub(crate) enum ClipboardWrite {
    Local,
    Terminal,
}

pub(crate) trait TextClipboard {
    fn set_text(&mut self, text: String) -> Result<(), String>;

    fn offer_text(&mut self, text: String) -> Result<ClipboardWrite, String> {
        self.set_text(text).map(|()| ClipboardWrite::Local)
    }
}

pub(crate) struct SystemClipboard {
    local: Option<arboard::Clipboard>,
    terminal: bool,
}

impl Default for SystemClipboard {
    fn default() -> Self {
        Self {
            local: None,
            terminal: io::stdout().is_terminal(),
        }
    }
}

impl SystemClipboard {
    fn set_local(&mut self, text: String) -> Result<(), String> {
        if self.local.is_none() {
            self.local = Some(arboard::Clipboard::new().map_err(|error| error.to_string())?);
        }
        self.local
            .as_mut()
            .unwrap()
            .set_text(text)
            .map_err(|error| error.to_string())
    }
}

impl TextClipboard for SystemClipboard {
    fn set_text(&mut self, text: String) -> Result<(), String> {
        self.offer_text(text).map(|_| ())
    }

    fn offer_text(&mut self, text: String) -> Result<ClipboardWrite, String> {
        let sent = self.terminal && matches!(osc52(&mut io::stdout().lock(), &text), Ok(true));
        let local = self.set_local(text);
        if sent {
            Ok(ClipboardWrite::Terminal)
        } else {
            local.map(|()| ClipboardWrite::Local)
        }
    }
}

/// Writes the OSC 52 copy sequence for `text`; `false` when it is too large.
fn osc52(out: &mut impl Write, text: &str) -> io::Result<bool> {
    let encoded = base64::engine::general_purpose::STANDARD.encode(text);
    if encoded.len() > OSC52_MAX_ENCODED {
        return Ok(false);
    }
    write!(out, "\x1b]52;c;{encoded}\x07")?;
    out.flush()?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn osc52_encodes_the_text_and_skips_oversized_copies() {
        let mut out = Vec::new();
        assert!(osc52(&mut out, "hé\n").unwrap());
        assert_eq!(out, b"\x1b]52;c;aMOpCg==\x07");
        let mut out = Vec::new();
        let big = "x".repeat(OSC52_MAX_ENCODED / 4 * 3 + 1);
        assert!(!osc52(&mut out, &big).unwrap());
        assert!(out.is_empty());
    }
}
