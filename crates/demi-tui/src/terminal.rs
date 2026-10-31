//! Terminal lifecycle and the reusable inline-suspend boundary.

use std::io::{self, Write};
use std::panic::{self, PanicHookInfo};
use std::sync::Once;
use std::sync::atomic::{AtomicBool, Ordering};

use crossterm::event::{
    DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
    KeyboardEnhancementFlags, PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};

static ACTIVE: AtomicBool = AtomicBool::new(false);
static PANIC_HOOK: Once = Once::new();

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
    let _ = out.write_all(b"\x1b]2;\x1b\\");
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
