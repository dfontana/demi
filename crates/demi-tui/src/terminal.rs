//! Terminal lifecycle and the reusable inline-suspend boundary.

pub(crate) mod alerts;
pub(crate) mod clipboard;
pub(crate) mod drop;
mod input;
pub(crate) mod links;
mod path;
pub(crate) mod probe;
mod status;

pub(crate) use input::{Input, PasteRefusal};
pub(crate) use path::{Screen, TerminalPath};

use std::io::{self, Write};
use std::panic::{self, PanicHookInfo};
use std::sync::Once;
use std::sync::atomic::{AtomicBool, Ordering};

use crossterm::event::{
    DisableBracketedPaste, DisableFocusChange, DisableMouseCapture, EnableBracketedPaste,
    EnableFocusChange, EnableMouseCapture, KeyCode, KeyEvent, KeyEventKind, KeyModifiers,
    KeyboardEnhancementFlags, PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};

static ACTIVE: AtomicBool = AtomicBool::new(false);
static ALL_KEY_EVENTS: AtomicBool = AtomicBool::new(false);
static PANIC_HOOK: Once = Once::new();
const BASE_KEYS: KeyboardEnhancementFlags = KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
    .union(KeyboardEnhancementFlags::REPORT_EVENT_TYPES)
    .union(KeyboardEnhancementFlags::REPORT_ALTERNATE_KEYS);

/// Kitty only reports repeats and releases of printable keys with flag 8.
/// Fresh presses matter in the leader, reviews, issue reader, Directors and Updates.
/// Legacy terminals may ignore this request and send raw repeat bytes.
pub(crate) fn report_all_key_events(out: &mut impl Write, enabled: bool) -> io::Result<()> {
    if ALL_KEY_EVENTS.load(Ordering::Relaxed) != enabled {
        let flags = if enabled {
            BASE_KEYS | KeyboardEnhancementFlags::REPORT_ALL_KEYS_AS_ESCAPE_CODES
        } else {
            BASE_KEYS
        };
        write!(out, "\x1b[={}u", flags.bits())?;
        out.flush()?;
        ALL_KEY_EVENTS.store(enabled, Ordering::Relaxed);
    }
    Ok(())
}

fn set_title(out: &mut impl Write, title: &str) -> io::Result<()> {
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
        DisableFocusChange,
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
        EnableFocusChange,
        EnableBracketedPaste,
        PushKeyboardEnhancementFlags(BASE_KEYS)
    )?;
    ALL_KEY_EVENTS.store(false, Ordering::Relaxed);
    set_title(&mut out, "demi")?;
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

/// Temporarily leave raw mode, the alternate screen, mouse capture, focus
/// reporting and kitty keyboard flags while a host runs an inline command. The terminal is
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
