//! Terminal lifecycle and the reusable inline-suspend boundary.

use std::io::{self, Write};
use std::panic::{self, PanicHookInfo};
use std::sync::Once;
use std::sync::atomic::{AtomicBool, Ordering};

use crossterm::event::{
    DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture, KeyCode,
    KeyEvent, KeyEventKind, KeyModifiers, KeyboardEnhancementFlags, PopKeyboardEnhancementFlags,
    PushKeyboardEnhancementFlags,
};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};

static ACTIVE: AtomicBool = AtomicBool::new(false);
static PANIC_HOOK: Once = Once::new();

pub(crate) fn set_title(out: &mut impl Write, title: &str) -> io::Result<()> {
    write!(out, "\x1b]2;{title}\x1b\\")
}

/// Accept each delivered press/repeat once, never a key release. Crossterm
/// decodes legacy ASCII BS (0x08) as Ctrl+H, whereas DEL (0x7f) and kitty's
/// encoded Backspace are already `Backspace`. At this boundary an explicit
/// Ctrl+H is indistinguishable from ASCII BS; treat that exact chord alike.
pub(crate) fn input_key(mut event: KeyEvent) -> Option<KeyEvent> {
    if !matches!(event.kind, KeyEventKind::Press | KeyEventKind::Repeat) {
        return None;
    }
    if event.code == KeyCode::Char('h') && event.modifiers == KeyModifiers::CONTROL {
        event.code = KeyCode::Backspace;
        event.modifiers.remove(KeyModifiers::CONTROL);
    }
    Some(event)
}

fn install_panic_hook() {
    PANIC_HOOK.call_once(|| {
        let previous = panic::take_hook();
        panic::set_hook(Box::new(move |info: &PanicHookInfo<'_>| {
            restore_terminal();
            previous(info);
        }));
    });
}

fn restore_terminal() {
    if !ACTIVE.swap(false, Ordering::SeqCst) {
        return;
    }
    let mut out = io::stdout().lock();
    let _ = set_title(&mut out, "");
    let _ = execute!(
        out,
        PopKeyboardEnhancementFlags,
        DisableMouseCapture,
        DisableBracketedPaste,
        LeaveAlternateScreen
    );
    let _ = disable_raw_mode();
    let _ = out.flush();
}

fn initialize_terminal() -> io::Result<()> {
    enable_raw_mode()?;
    ACTIVE.store(true, Ordering::SeqCst);
    let mut out = io::stdout().lock();
    execute!(
        out,
        EnterAlternateScreen,
        EnableMouseCapture,
        EnableBracketedPaste,
        PushKeyboardEnhancementFlags(
            KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
                | KeyboardEnhancementFlags::REPORT_EVENT_TYPES
                | KeyboardEnhancementFlags::REPORT_ALTERNATE_KEYS
        )
    )?;
    out.flush()
}

pub(crate) struct TerminalGuard {
    _private: (),
}

impl TerminalGuard {
    pub(crate) fn enter() -> io::Result<Self> {
        install_panic_hook();
        if let Err(error) = initialize_terminal() {
            restore_terminal();
            return Err(error);
        }
        Ok(Self { _private: () })
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        restore_terminal();
    }
}

struct ResumeGuard;

impl Drop for ResumeGuard {
    fn drop(&mut self) {
        if let Err(error) = initialize_terminal() {
            let _ = writeln!(io::stderr(), "demi: failed to restore terminal: {error}");
        }
    }
}

/// Temporarily leave raw mode, the alternate screen, mouse capture and kitty
/// keyboard flags while a host runs an inline command. The terminal is
/// restored after success, failure, or unwinding. If no Demi terminal is
/// active this simply runs the closure.
pub fn with_terminal_suspended<T>(f: impl FnOnce() -> T) -> io::Result<T> {
    if !ACTIVE.load(Ordering::SeqCst) {
        return Ok(f());
    }
    restore_terminal();
    let resume = ResumeGuard;
    let result = f();
    // Explicitly restore before returning; ResumeGuard remains as the panic
    // path fallback and becomes a no-op after the next enter/drop cycle.
    initialize_terminal()?;
    std::mem::forget(resume);
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyEventState;

    #[test]
    fn set_title_writes_osc_2_with_st_terminator_and_empty_reset() {
        let mut out = Vec::new();
        set_title(&mut out, "demi (3)").unwrap();
        set_title(&mut out, "").unwrap();
        assert_eq!(out, b"\x1b]2;demi (3)\x1b\\\x1b]2;\x1b\\");
    }

    #[test]
    fn ascii_bs_normalization_preserves_kind_and_state_but_not_extra_modifiers() {
        for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
            let event = KeyEvent::new_with_kind_and_state(
                KeyCode::Char('h'),
                KeyModifiers::CONTROL,
                kind,
                KeyEventState::CAPS_LOCK,
            );
            let normalized = input_key(event).unwrap();
            assert_eq!(normalized.code, KeyCode::Backspace);
            assert!(normalized.modifiers.is_empty());
            assert_eq!(normalized.kind, kind);
            assert_eq!(normalized.state, event.state);
        }
        for modifiers in [
            KeyModifiers::NONE,
            KeyModifiers::ALT,
            KeyModifiers::CONTROL | KeyModifiers::ALT,
            KeyModifiers::CONTROL | KeyModifiers::SHIFT,
        ] {
            let event = KeyEvent::new(KeyCode::Char('h'), modifiers);
            assert_eq!(input_key(event), Some(event));
        }
        let release = KeyEvent::new_with_kind(
            KeyCode::Char('h'),
            KeyModifiers::CONTROL,
            KeyEventKind::Release,
        );
        assert_eq!(input_key(release), None);
    }
}
