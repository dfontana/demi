//! Incremental input framing. A terminal reply is never reconstructed from
//! keys. Only the ambiguous, unadorned ESC has a key timeout: once a frame
//! is recognizable, a slow read cannot turn its payload into shortcuts.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers, MediaKeyCode,
    ModifierKeyCode, MouseButton, MouseEvent, MouseEventKind,
};

const ESC: u8 = 0x1b;
const BEL: u8 = 0x07;
const CAN: u8 = 0x18;
const SUB: u8 = 0x1a;
const KEY_GAP: Duration = Duration::from_millis(35);
const MAX_READ: usize = 8192;
const MAX_SEQUENCE: usize = 256;
const MAX_STRING: usize = 256 * 1024;
const MAX_PASTE: usize = 1024 * 1024;
// Only complete, adjacent identifiers we use. Do not guess what a late
// cursor, Alt, or other key might have been after a bare Esc was delivered.
const LATE_MARKERS: &[&[u8]] = &[
    b"[200~", b"]5522;", b"]72;", b"]99;", b"]7501;", b"[?5522;", b"_Gi=",
];
const PASTE_END: &[u8] = b"\x1b[201~";

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum PasteRefusal {
    LateOpener,
    TooLarge,
    InvalidUtf8,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Input {
    Event(Event),
    PasteRefused(PasteRefusal),
    Osc(Vec<u8>),
    /// An OSC ended but could not be delivered. Abort any dependent transfer.
    InvalidOsc,
    Apc(Vec<u8>),
    Reply(Vec<u8>),
}

#[derive(Default)]
pub(crate) struct Decoder {
    pending: VecDeque<u8>,
    read_at: Option<Instant>,
    after_gap: bool,
    retiring_frame: bool,
    state: State,
    body: Vec<u8>,
}

#[derive(Default)]
enum State {
    #[default]
    Ground,
    Escape(Instant),
    /// `body` holds a possible marker. Its first `retired` bytes belong
    /// to an earlier terminal lease and must never become keystrokes.
    AfterEscape {
        retired: usize,
    },
    Utf8 {
        bytes: [u8; 4],
        used: usize,
        len: usize,
        alt: KeyModifiers,
    },
    Sequence(Sequence),
    X10 {
        data: [u8; 3],
        used: usize,
    },
    String {
        kind: StringKind,
        esc: bool,
        discarded: bool,
    },
    Paste {
        matched: usize,
        refusal: Option<PasteRefusal>,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Sequence {
    Csi,
    Ss3,
    LinuxFunction,
    Discard,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StringKind {
    Osc,
    Apc,
    Ignored,
}

impl Decoder {
    /// Append a single read of up to 8192 bytes. Drain `next` before pushing
    /// another read. The timestamp belongs to the bytes, not their dispatch.
    pub(crate) fn push(&mut self, bytes: &[u8], now: Instant) {
        assert!(bytes.len() <= MAX_READ && self.pending.is_empty());
        if bytes.is_empty() {
            return;
        }
        self.after_gap = self
            .read_at
            .is_some_and(|then| now.saturating_duration_since(then) >= KEY_GAP);
        self.read_at = Some(now);
        self.pending.extend(bytes);
    }

    pub(crate) fn next(&mut self, now: Instant) -> Option<Input> {
        loop {
            if let State::Escape(deadline) = self.state
                && if self.pending.is_empty() {
                    now >= deadline
                } else {
                    self.read_at.is_some_and(|t| t >= deadline)
                }
            {
                self.state = State::AfterEscape { retired: 0 };
                return Some(key(KeyCode::Esc, KeyModifiers::NONE));
            }
            let byte = self.pending.pop_front()?;
            let after_gap = std::mem::take(&mut self.after_gap);
            let input = self.accept(byte, after_gap);
            // Painting earlier keys can take longer than KEY_GAP. At a read
            // boundary, give the next read a chance before declaring Esc:
            // the rest of the frame may already be in the terminal queue.
            if self.pending.is_empty() && matches!(self.state, State::Escape(_)) {
                self.state = State::Escape(now + KEY_GAP);
            }
            if self.retiring_frame {
                // Consume only through the end of the old recognizable
                // frame. Its tail is neither a new key nor a new grant.
                self.retiring_frame = !matches!(self.state, State::Ground | State::Escape(_));
            } else if input.is_some() {
                return input;
            }
        }
    }

    /// Discard input already read for the previous lease. An unfinished
    /// control string or paste still owns its tail; keep just its framing.
    pub(crate) fn retire(&mut self) {
        let now = Instant::now();
        while self.next(now).is_some() {}
        self.retiring_frame = true;
        match &mut self.state {
            State::String { discarded, .. } => {
                *discarded = true;
                self.body.clear();
            }
            State::Paste { .. } => self.body.clear(),
            State::Sequence(_) | State::X10 { .. } => {}
            State::Escape(_) | State::AfterEscape { .. } => {
                self.state = State::AfterEscape {
                    retired: self.body.len(),
                };
            }
            State::Ground | State::Utf8 { .. } => {
                self.state = State::Ground;
                self.retiring_frame = false;
            }
        }
        self.read_at = None;
    }

    /// Maximum poll delay before a pending ESC becomes a key. `None` means
    /// additional bytes, not a timer, are needed to produce another event.
    pub(crate) fn wait(&self, now: Instant) -> Option<Duration> {
        if !self.pending.is_empty() {
            Some(Duration::ZERO)
        } else if let State::Escape(deadline) = self.state {
            Some(deadline.saturating_duration_since(now))
        } else {
            None
        }
    }

    /// A legacy Alt+P, for instance, is indistinguishable from DCS.
    /// Offer recovery, but never use silence to turn payload into keys.
    pub(super) fn waiting_for_control(&self, now: Instant) -> bool {
        matches!(self.state, State::String { .. })
            && self
                .read_at
                .is_some_and(|at| now.saturating_duration_since(at) >= Duration::from_secs(1))
    }

    fn accept(&mut self, byte: u8, after_gap: bool) -> Option<Input> {
        match std::mem::take(&mut self.state) {
            State::Ground => self.legacy(byte, KeyModifiers::NONE),
            State::AfterEscape { retired } => {
                self.after_escape(byte, retired);
                None
            }
            State::Escape(_) => {
                match byte {
                    b'[' => self.state = State::Sequence(Sequence::Csi),
                    b'O' => self.state = State::Sequence(Sequence::Ss3),
                    b']' => self.start_string(StringKind::Osc),
                    b'_' => self.start_string(StringKind::Apc),
                    b'P' | b'^' | b'X' => self.start_string(StringKind::Ignored),
                    b'\\' => {} // Stray string terminator is not Alt+backslash.
                    ESC => {
                        self.legacy(ESC, KeyModifiers::NONE);
                        return Some(key(KeyCode::Esc, KeyModifiers::NONE));
                    }
                    _ => return self.legacy(byte, KeyModifiers::ALT),
                }
                None
            }
            State::Utf8 {
                mut bytes,
                mut used,
                len,
                alt,
            } => {
                if !(0x80..=0xbf).contains(&byte) {
                    return self.legacy(byte, KeyModifiers::NONE);
                }
                bytes[used] = byte;
                used += 1;
                if used == len {
                    return std::str::from_utf8(&bytes[..len])
                        .ok()?
                        .chars()
                        .next()
                        .map(|c| legacy_char(c, alt));
                }
                self.state = State::Utf8 {
                    bytes,
                    used,
                    len,
                    alt,
                };
                None
            }
            State::Sequence(kind) => self.sequence_byte(kind, byte, after_gap),
            State::X10 { mut data, mut used } => {
                // The three-byte X10 payload has no delimiter. On malformed
                // coordinates consume the rest instead of typing them.
                if byte < 32 {
                    self.retiring_frame = true;
                }
                data[used] = byte.saturating_sub(32);
                used += 1;
                if used == data.len() {
                    mouse(data[0].into(), data[1].into(), data[2].into(), false)
                } else {
                    self.state = State::X10 { data, used };
                    None
                }
            }
            State::String {
                kind,
                esc,
                discarded,
            } => self.string_byte(kind, esc, discarded, byte, after_gap),
            State::Paste { matched, refusal } => self.paste_byte(matched, refusal, byte),
        }
    }

    fn after_escape(&mut self, byte: u8, retired: usize) {
        self.body.push(byte);
        let Some(marker) = LATE_MARKERS.iter().find(|m| m.starts_with(&self.body)) else {
            // At most six ASCII prefix bytes plus the disambiguating byte.
            // Decode the current lease's keys in order, without the old Esc.
            for &ch in self.body[retired..].iter().rev() {
                self.pending.push_front(ch);
            }
            self.body.clear();
            return;
        };
        if self.body.len() < marker.len() {
            self.state = State::AfterEscape { retired };
            return;
        }

        // The Esc may already have changed the destination. Consume framing
        // only: never grant a paste, install a capability, or accept data.
        // For a transfer, surface InvalidOsc at the end to abort any partial
        // transaction. Passive replies must not cancel unrelated operations.
        self.body.clear();
        self.state = match *marker {
            b"[200~" => State::Paste {
                matched: 0,
                refusal: Some(PasteRefusal::LateOpener),
            },
            b"[?5522;" => State::Sequence(Sequence::Discard),
            _ => {
                self.retiring_frame |= !matches!(*marker, b"]72;" | b"]5522;");
                State::String {
                    kind: if *marker == b"_Gi=" {
                        StringKind::Apc
                    } else {
                        StringKind::Osc
                    },
                    esc: false,
                    discarded: true,
                }
            }
        };
    }

    fn legacy(&mut self, byte: u8, mods: KeyModifiers) -> Option<Input> {
        match byte {
            ESC => {
                self.state = State::Escape(self.read_at.expect("read in progress") + KEY_GAP);
                None
            }
            b'\r' => Some(key(KeyCode::Enter, mods)),
            b'\t' => Some(key(KeyCode::Tab, mods)),
            0x7f => Some(key(KeyCode::Backspace, mods)),
            0 => Some(key(KeyCode::Char(' '), mods | KeyModifiers::CONTROL)),
            1..=26 => Some(key(
                KeyCode::Char((b'a' + byte - 1).into()),
                mods | KeyModifiers::CONTROL,
            )),
            28..=31 => Some(key(
                KeyCode::Char((b'4' + byte - 28).into()),
                mods | KeyModifiers::CONTROL,
            )),
            32..=126 => Some(legacy_char(byte.into(), mods)),
            0xc2..=0xf4 => {
                let len = match byte {
                    0xc2..=0xdf => 2,
                    0xe0..=0xef => 3,
                    _ => 4,
                };
                self.state = State::Utf8 {
                    bytes: [byte, 0, 0, 0],
                    used: 1,
                    len,
                    alt: mods,
                };
                None
            }
            _ => None, // Not a legal UTF-8 start byte.
        }
    }

    fn sequence_byte(&mut self, kind: Sequence, byte: u8, after_gap: bool) -> Option<Input> {
        if matches!(byte, ESC | CAN | SUB) {
            self.body.clear();
            if byte == ESC {
                return self.legacy(ESC, KeyModifiers::NONE);
            }
            return None;
        }
        if kind == Sequence::Csi && self.body.is_empty() && byte == b'[' {
            self.state = State::Sequence(Sequence::LinuxFunction);
            return None;
        }
        if !(0x40..=0x7e).contains(&byte) {
            if kind == Sequence::Discard || !(0x20..=0x3f).contains(&byte) {
                self.body.clear();
                self.state = State::Sequence(Sequence::Discard);
            } else if append(&mut self.body, &[byte], MAX_SEQUENCE) {
                self.state = State::Sequence(kind);
            } else {
                self.state = State::Sequence(Sequence::Discard);
            }
            return None;
        }
        if kind == Sequence::Csi && self.body.is_empty() && byte == b'M' {
            self.state = State::X10 {
                data: [0; 3],
                used: 0,
            };
            return None;
        }
        if kind == Sequence::Csi && self.body == b"200" && byte == b'~' {
            self.body.clear();
            self.state = State::Paste {
                matched: 0,
                refusal: None,
            };
            return None;
        }
        // The first character of a separate read can disprove an interrupted
        // DA1 probe. Never replay the prefix or digits which might have been
        // part of that reply. Other private CSI forms keep their normal rules.
        if kind == Sequence::Csi
            && after_gap
            && byte.is_ascii_alphabetic()
            && !matches!(byte, b'c' | b'u')
            && self
                .body
                .strip_prefix(b"?")
                .filter(|body| body.contains(&b';'))
                .is_some_and(|body| body.iter().all(|b| b.is_ascii_digit() || *b == b';'))
        {
            self.body.clear();
            return self.legacy(byte, KeyModifiers::NONE);
        }
        let input = sequence(kind, &self.body, byte);
        self.body.clear();
        input
    }

    fn start_string(&mut self, kind: StringKind) {
        self.state = State::String {
            kind,
            esc: false,
            discarded: kind == StringKind::Ignored,
        };
    }

    fn string_byte(
        &mut self,
        kind: StringKind,
        esc: bool,
        mut discarded: bool,
        byte: u8,
        after_gap: bool,
    ) -> Option<Input> {
        if matches!(byte, CAN | SUB) {
            self.body.clear();
            return (kind == StringKind::Osc).then_some(Input::InvalidOsc);
        }
        if (esc && byte == b'\\') || (kind == StringKind::Osc && byte == BEL) {
            if discarded || (esc && byte == BEL) {
                self.body.clear();
                return (kind == StringKind::Osc).then_some(Input::InvalidOsc);
            }
            let body = std::mem::take(&mut self.body);
            return match kind {
                StringKind::Osc => Some(Input::Osc(body)),
                StringKind::Apc => Some(Input::Apc(body)),
                StringKind::Ignored => None,
            };
        }
        // Only the fixed success answer to Demi's graphics query can be
        // disproved this way (error replies begin with E…). Do not do this
        // for OSC, error APCs, oversize frames, or inline payload bytes.
        if kind == StringKind::Apc
            && after_gap
            && !esc
            && !discarded
            && (0x20..=0x7e).contains(&byte)
            && (self.body == b"Gi=31;OK" || (self.body == b"Gi=31;O" && byte != b'K'))
        {
            self.body.clear();
            return self.legacy(byte, KeyModifiers::NONE);
        }
        if !discarded {
            if esc || (byte < 0x20 && byte != ESC) || byte == 0x7f {
                // Bad string, including nested escape sequences. Keep it
                // opaque through a terminator or explicit cancellation.
                self.body.clear();
                discarded = true;
            } else if byte != ESC {
                discarded = !append(&mut self.body, &[byte], MAX_STRING);
            }
        }
        self.state = State::String {
            kind,
            esc: byte == ESC,
            discarded,
        };
        None
    }

    fn paste_byte(
        &mut self,
        matched: usize,
        mut refusal: Option<PasteRefusal>,
        byte: u8,
    ) -> Option<Input> {
        let matched = if byte == PASTE_END[matched] {
            matched + 1
        } else {
            // No internal ESC in the marker: the only overlapping prefix
            // starts at the new byte. Everything else is literal paste text.
            if !self.retiring_frame
                && refusal.is_none()
                && (!append(&mut self.body, &PASTE_END[..matched], MAX_PASTE)
                    || (byte != ESC && !append(&mut self.body, &[byte], MAX_PASTE)))
            {
                refusal = Some(PasteRefusal::TooLarge);
            }
            usize::from(byte == ESC)
        };
        if matched == PASTE_END.len() {
            if let Some(reason) = refusal {
                return Some(Input::PasteRefused(reason));
            }
            return Some(match String::from_utf8(std::mem::take(&mut self.body)) {
                Ok(text) => Input::Event(Event::Paste(text)),
                Err(_) => Input::PasteRefused(PasteRefusal::InvalidUtf8),
            });
        }
        self.state = State::Paste { matched, refusal };
        None
    }
}

fn append(buf: &mut Vec<u8>, bytes: &[u8], max: usize) -> bool {
    if buf.len() + bytes.len() > max {
        *buf = Vec::new();
        false
    } else {
        buf.extend_from_slice(bytes);
        true
    }
}

fn key(code: KeyCode, mods: KeyModifiers) -> Input {
    Input::Event(Event::Key(KeyEvent::new(code, mods)))
}

fn legacy_char(c: char, mut mods: KeyModifiers) -> Input {
    if c.is_uppercase() {
        mods |= KeyModifiers::SHIFT;
    }
    key(KeyCode::Char(c), mods)
}

fn number(s: &str) -> Option<u32> {
    (!s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        .then(|| s.parse().ok())
        .flatten()
}

fn numeric_fields(s: &str) -> bool {
    s.split(';').all(|part| number(part).is_some())
}

fn sequence(kind: Sequence, body: &[u8], final_byte: u8) -> Option<Input> {
    let params = std::str::from_utf8(body).ok()?;
    match kind {
        Sequence::Discard => return None,
        Sequence::LinuxFunction => {
            return match final_byte {
                b'A'..=b'E' if body.is_empty() => {
                    Some(key(KeyCode::F(final_byte - b'A' + 1), KeyModifiers::NONE))
                }
                _ => None,
            };
        }
        Sequence::Ss3 => return letter_key(params, final_byte, true),
        Sequence::Csi => {}
    }
    if let Some(private) = params
        .strip_prefix('?')
        .or_else(|| params.strip_prefix('>'))
    {
        let recognized = match final_byte {
            b'c' => numeric_fields(private), // DA1 and DA2
            b'u' if params.starts_with('?') => number(private).is_some(), // keyboard flags
            b'y' if params.starts_with('?') => private
                .strip_suffix('$')
                .and_then(|fields| fields.split_once(';'))
                .is_some_and(|(mode, state)| number(mode).is_some() && number(state).is_some()),
            _ => false,
        };
        return recognized.then(|| {
            let mut reply = Vec::with_capacity(body.len() + 3);
            reply.extend_from_slice(b"\x1b[");
            reply.extend_from_slice(body);
            reply.push(final_byte);
            Input::Reply(reply)
        });
    }
    match final_byte {
        b'I' if body.is_empty() => Some(Input::Event(Event::FocusGained)),
        b'O' if body.is_empty() => Some(Input::Event(Event::FocusLost)),
        b'M' | b'm' if params.starts_with('<') => mouse_fields(&params[1..], final_byte == b'm', 0),
        b'M' => mouse_fields(params, false, 32), // urxvt 1015
        b'u' => unicode_key(params),
        b'~' => tilde_key(params),
        _ => letter_key(params, final_byte, false),
    }
}

fn letter_key(params: &str, final_byte: u8, ss3: bool) -> Option<Input> {
    let code = match final_byte {
        b'A' => KeyCode::Up,
        b'B' => KeyCode::Down,
        b'C' => KeyCode::Right,
        b'D' => KeyCode::Left,
        b'E' => KeyCode::KeypadBegin,
        b'F' => KeyCode::End,
        b'H' => KeyCode::Home,
        b'P'..=b'S' => KeyCode::F(final_byte - b'P' + 1),
        b'Z' => KeyCode::BackTab,
        b'M' if ss3 => KeyCode::Enter,
        b'p'..=b'y' if ss3 => KeyCode::Char((b'0' + final_byte - b'p').into()),
        b'j' if ss3 => KeyCode::Char('*'),
        b'k' if ss3 => KeyCode::Char('+'),
        b'l' if ss3 => KeyCode::Char(','),
        b'm' if ss3 => KeyCode::Char('-'),
        b'n' if ss3 => KeyCode::Char('.'),
        b'o' if ss3 => KeyCode::Char('/'),
        b'X' if ss3 => KeyCode::Char('='),
        _ => return None,
    };
    let modifier = match params.split_once(';') {
        Some(("1" | "", mods)) => mods,
        Some(_) => return None,
        None => params, // Some xterm variants omit the leading 1;.
    };
    let mut event = keyboard_event(code, modifier)?;
    if code == KeyCode::BackTab {
        event.modifiers |= KeyModifiers::SHIFT;
    }
    if ss3 && matches!(final_byte, b'M' | b'X' | b'j'..=b'y') {
        event.state |= KeyEventState::KEYPAD;
    }
    Some(Input::Event(Event::Key(event)))
}

fn tilde_key(params: &str) -> Option<Input> {
    let mut fields = params.split(';');
    let id = number(fields.next()?)?;
    let modifier = fields.next().unwrap_or_default();
    let code = match id {
        1 | 7 => KeyCode::Home,
        2 => KeyCode::Insert,
        3 => KeyCode::Delete,
        4 | 8 => KeyCode::End,
        5 => KeyCode::PageUp,
        6 => KeyCode::PageDown,
        11..=15 => KeyCode::F((id - 10) as u8),
        17..=21 => KeyCode::F((id - 11) as u8),
        23..=26 => KeyCode::F((id - 12) as u8),
        28..=29 => KeyCode::F((id - 13) as u8),
        31..=34 => KeyCode::F((id - 14) as u8),
        27 => {
            // xterm modifyOtherKeys, the older alternative to CSI u.
            let scalar = fields.next()?;
            return fields
                .next()
                .is_none()
                .then(|| encoded_key(scalar, modifier))
                .flatten();
        }
        _ => return None,
    };
    if fields.next().is_some() {
        return None;
    }
    Some(Input::Event(Event::Key(keyboard_event(code, modifier)?)))
}

fn unicode_key(params: &str) -> Option<Input> {
    let mut fields = params.split(';');
    let scalar = fields.next()?;
    let modifier = fields.next().unwrap_or_default();
    // Kitty's optional associated text has no separate place in KeyEvent.
    // As with Crossterm, use the key rather than synthesizing extra presses.
    if let Some(text) = fields.next()
        && !text.is_empty()
        && !text
            .split(':')
            .all(|s| number(s).and_then(char::from_u32).is_some())
    {
        return None;
    }
    if fields.next().is_some() {
        return None;
    }
    encoded_key(scalar, modifier)
}

fn encoded_key(scalar: &str, modifier: &str) -> Option<Input> {
    let mut codepoints = scalar.split(':');
    let primary = number(codepoints.next()?)?;
    let shifted = codepoints.next().unwrap_or_default();
    let base = codepoints.next().unwrap_or_default();
    if codepoints.next().is_some()
        || (!base.is_empty() && number(base).and_then(char::from_u32).is_none())
    {
        return None;
    }
    let shifted = if shifted.is_empty() {
        None
    } else {
        Some(char::from_u32(number(shifted)?)?)
    };
    let (code, state) = kitty_key(primary)?;
    let mut event = keyboard_event(code, modifier)?;
    event.state |= state;
    if let KeyCode::Modifier(which) = code {
        event.modifiers |= modifier_key(which);
    }
    if event.modifiers.contains(KeyModifiers::SHIFT) {
        if let Some(c) = shifted {
            event.code = KeyCode::Char(c);
            event.modifiers.remove(KeyModifiers::SHIFT);
        } else if event.code == KeyCode::Tab {
            event.code = KeyCode::BackTab;
        }
    }
    Some(Input::Event(Event::Key(event)))
}

fn keyboard_event(code: KeyCode, field: &str) -> Option<KeyEvent> {
    let (mods, kind) = field.split_once(':').unwrap_or((field, ""));
    let bits = if mods.is_empty() {
        0
    } else {
        u8::try_from(number(mods)?.checked_sub(1)?).ok()?
    };
    let kind = match kind {
        "" | "1" => KeyEventKind::Press,
        "2" => KeyEventKind::Repeat,
        "3" => KeyEventKind::Release,
        _ => return None,
    };
    // Kitty puts Alt second and Control third, unlike Crossterm's bitflags.
    let mut modifiers = KeyModifiers::NONE;
    for (i, modifier) in [
        KeyModifiers::SHIFT,
        KeyModifiers::ALT,
        KeyModifiers::CONTROL,
        KeyModifiers::SUPER,
        KeyModifiers::HYPER,
        KeyModifiers::META,
    ]
    .into_iter()
    .enumerate()
    {
        if bits & (1 << i) != 0 {
            modifiers |= modifier;
        }
    }
    let mut state = KeyEventState::NONE;
    if bits & 64 != 0 {
        state |= KeyEventState::CAPS_LOCK;
    }
    if bits & 128 != 0 {
        state |= KeyEventState::NUM_LOCK;
    }
    Some(KeyEvent::new_with_kind_and_state(
        code, modifiers, kind, state,
    ))
}

// Kitty's published functional-key table: contiguous ranges for F keys,
// keypad, media and physical modifier keys; Unicode otherwise.
fn kitty_key(id: u32) -> Option<(KeyCode, KeyEventState)> {
    let code = match id {
        9 => KeyCode::Tab,
        13 => KeyCode::Enter,
        27 => KeyCode::Esc,
        127 => KeyCode::Backspace,
        57358 => KeyCode::CapsLock,
        57359 => KeyCode::ScrollLock,
        57360 => KeyCode::NumLock,
        57361 => KeyCode::PrintScreen,
        57362 => KeyCode::Pause,
        57363 => KeyCode::Menu,
        57376..=57398 => KeyCode::F((id - 57363) as u8),
        57399..=57427 => {
            let code = match id {
                57399..=57408 => KeyCode::Char((b'0' + (id - 57399) as u8).into()),
                57409..=57416 => "./*-+\r=,".chars().nth((id - 57409) as usize).map(|c| {
                    if c == '\r' {
                        KeyCode::Enter
                    } else {
                        KeyCode::Char(c)
                    }
                })?,
                _ => [
                    KeyCode::Left,
                    KeyCode::Right,
                    KeyCode::Up,
                    KeyCode::Down,
                    KeyCode::PageUp,
                    KeyCode::PageDown,
                    KeyCode::Home,
                    KeyCode::End,
                    KeyCode::Insert,
                    KeyCode::Delete,
                    KeyCode::KeypadBegin,
                ][(id - 57417) as usize],
            };
            return Some((code, KeyEventState::KEYPAD));
        }
        57428..=57440 => KeyCode::Media(
            [
                MediaKeyCode::Play,
                MediaKeyCode::Pause,
                MediaKeyCode::PlayPause,
                MediaKeyCode::Reverse,
                MediaKeyCode::Stop,
                MediaKeyCode::FastForward,
                MediaKeyCode::Rewind,
                MediaKeyCode::TrackNext,
                MediaKeyCode::TrackPrevious,
                MediaKeyCode::Record,
                MediaKeyCode::LowerVolume,
                MediaKeyCode::RaiseVolume,
                MediaKeyCode::MuteVolume,
            ][(id - 57428) as usize],
        ),
        57441..=57454 => KeyCode::Modifier(
            [
                ModifierKeyCode::LeftShift,
                ModifierKeyCode::LeftControl,
                ModifierKeyCode::LeftAlt,
                ModifierKeyCode::LeftSuper,
                ModifierKeyCode::LeftHyper,
                ModifierKeyCode::LeftMeta,
                ModifierKeyCode::RightShift,
                ModifierKeyCode::RightControl,
                ModifierKeyCode::RightAlt,
                ModifierKeyCode::RightSuper,
                ModifierKeyCode::RightHyper,
                ModifierKeyCode::RightMeta,
                ModifierKeyCode::IsoLevel3Shift,
                ModifierKeyCode::IsoLevel5Shift,
            ][(id - 57441) as usize],
        ),
        _ => KeyCode::Char(char::from_u32(id)?),
    };
    Some((code, KeyEventState::NONE))
}

fn modifier_key(key: ModifierKeyCode) -> KeyModifiers {
    use ModifierKeyCode as M;
    match key {
        M::LeftShift | M::RightShift => KeyModifiers::SHIFT,
        M::LeftAlt | M::RightAlt => KeyModifiers::ALT,
        M::LeftControl | M::RightControl => KeyModifiers::CONTROL,
        M::LeftSuper | M::RightSuper => KeyModifiers::SUPER,
        M::LeftHyper | M::RightHyper => KeyModifiers::HYPER,
        M::LeftMeta | M::RightMeta => KeyModifiers::META,
        M::IsoLevel3Shift | M::IsoLevel5Shift => KeyModifiers::NONE,
    }
}

fn mouse_fields(params: &str, released: bool, offset: u32) -> Option<Input> {
    let mut fields = params.split(';');
    let b = number(fields.next()?)?.checked_sub(offset)?;
    let x = number(fields.next()?)?;
    let y = number(fields.next()?)?;
    if fields.any(|s| !s.is_empty()) {
        return None;
    }
    mouse(b, x, y, released)
}

fn mouse(b: u32, x: u32, y: u32, released: bool) -> Option<Input> {
    let mut modifiers = KeyModifiers::NONE;
    for (mask, modifier) in [
        (4, KeyModifiers::SHIFT),
        (8, KeyModifiers::ALT),
        (16, KeyModifiers::CONTROL),
    ] {
        if b & mask != 0 {
            modifiers |= modifier;
        }
    }
    let kind = match b & !28 {
        n @ (0..=2 | 32..=34) => {
            let button =
                [MouseButton::Left, MouseButton::Middle, MouseButton::Right][(n & 3) as usize];
            if released {
                MouseEventKind::Up(button)
            } else if n & 32 != 0 {
                MouseEventKind::Drag(button)
            } else {
                MouseEventKind::Down(button)
            }
        }
        3 => MouseEventKind::Up(MouseButton::Left), // Legacy protocols omit the released button.
        35 => MouseEventKind::Moved,
        64 => MouseEventKind::ScrollUp,
        65 => MouseEventKind::ScrollDown,
        66 => MouseEventKind::ScrollLeft,
        67 => MouseEventKind::ScrollRight,
        _ => return None,
    };
    Some(Input::Event(Event::Mouse(MouseEvent {
        kind,
        column: u16::try_from(x.checked_sub(1)?).ok()?,
        row: u16::try_from(y.checked_sub(1)?).ok()?,
        modifiers,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use KeyCode as K;
    use KeyEventKind::{Press, Release, Repeat};
    use KeyEventState as S;
    use KeyModifiers as M;

    fn feed(decoder: &mut Decoder, bytes: &[u8], now: Instant) -> Vec<Input> {
        decoder.push(bytes, now);
        std::iter::from_fn(|| decoder.next(now)).collect()
    }

    fn fresh(bytes: &[u8]) -> Vec<Input> {
        feed(&mut Decoder::default(), bytes, Instant::now())
    }

    fn kitty(code: K, mods: M, kind: KeyEventKind, state: S) -> Input {
        Input::Event(Event::Key(KeyEvent::new_with_kind_and_state(
            code, mods, kind, state,
        )))
    }

    #[test]
    fn lone_escape_times_out_but_buffered_sequences_use_arrival_time() {
        let (mut decoder, now) = (Decoder::default(), Instant::now());
        let end = now + KEY_GAP;
        assert!(feed(&mut decoder, b"\x1b", now).is_empty());
        assert_eq!(decoder.wait(now), Some(KEY_GAP));
        assert_eq!(decoder.wait(end), Some(Duration::ZERO));
        assert_eq!(decoder.next(end), Some(key(K::Esc, M::NONE)));
        assert_eq!(decoder.wait(end), None);

        assert!(feed(&mut decoder, b"\x1b", end).is_empty());
        decoder.push(b"[A", end + Duration::from_millis(20));
        assert_eq!(decoder.next(end + KEY_GAP), Some(key(K::Up, M::NONE)));
        assert_eq!(decoder.next(end + KEY_GAP), None);

        assert!(feed(&mut decoder, b"\x1b", end + KEY_GAP).is_empty());
        assert_eq!(
            feed(&mut decoder, b"i", end + 2 * KEY_GAP),
            [key(K::Esc, M::NONE), key(K::Char('i'), M::NONE)]
        );
    }

    #[test]
    fn late_paste_opener_quarantines_payload_across_every_split() {
        let suffix = b"[200~i\r\n q\x18\x1b[13u\x1b[201~z";
        let now = Instant::now();
        for cut in 0..=suffix.len() {
            let mut decoder = Decoder::default();
            assert!(feed(&mut decoder, b"\x1b", now).is_empty());
            let mut out = feed(
                &mut decoder,
                &suffix[..cut],
                now + Duration::from_millis(160),
            );
            out.extend(feed(
                &mut decoder,
                &suffix[cut..],
                now + Duration::from_secs(1),
            ));
            assert_eq!(
                out,
                [
                    key(K::Esc, M::NONE),
                    Input::PasteRefused(PasteRefusal::LateOpener),
                    key(K::Char('z'), M::NONE)
                ],
                "cut at {cut}"
            );
        }
    }

    #[test]
    fn delayed_terminal_replies_are_neither_keys_nor_grants() {
        for (suffix, transfer) in [
            (
                b"]5522;type=read:status=DATA:id=d1;bGl0ZXJhbA==".as_slice(),
                true,
            ),
            (b"]72;t=r:i=11:o=0;YWJj", true),
            (b"]99;i=1:p=?;p=title,body:o=unfocused", false),
            (b"]7501;?", false),
        ] {
            for end in [b"\x07".as_slice(), b"\x1b\\"] {
                let tail = [suffix, end].concat();
                let mut expected = Vec::new();
                if transfer {
                    expected.push(Input::InvalidOsc);
                }
                check_late_reply(&tail, expected);
            }
        }
        check_late_reply(b"[?5522;2$y", Vec::new());
        check_late_reply(b"_Gi=31;OK\x1b\\", Vec::new());
    }

    fn check_late_reply(tail: &[u8], mut expected: Vec<Input>) {
        let keys = b"i\x1b[A\x1bS";
        expected.extend(fresh(keys));
        for cut in 0..=tail.len() {
            let (mut decoder, now) = (Decoder::default(), Instant::now());
            assert!(feed(&mut decoder, b"\x1b", now).is_empty());
            assert_eq!(decoder.next(now + KEY_GAP), Some(key(K::Esc, M::NONE)));
            let mut out = feed(&mut decoder, &tail[..cut], now + Duration::from_millis(160));
            out.extend(feed(
                &mut decoder,
                &[&tail[cut..], keys].concat(),
                now + Duration::from_secs(1),
            ));
            assert_eq!(out, expected, "cut at {cut}");
        }
    }

    #[test]
    fn a_handoff_retires_only_the_old_prefix_or_reply() {
        let frame = b"]5522;type=paste:id=d1;dGV4dA==\x1b\\";
        for cut in 0..frame.len() {
            let (mut decoder, now) = (Decoder::default(), Instant::now());
            assert!(feed(&mut decoder, b"\x1b", now).is_empty());
            assert_eq!(
                feed(&mut decoder, &frame[..cut], now + KEY_GAP),
                [key(K::Esc, M::NONE)]
            );
            decoder.retire();
            assert_eq!(
                feed(
                    &mut decoder,
                    &[&frame[cut..], b"x"].concat(),
                    now + 2 * KEY_GAP
                ),
                fresh(b"x"),
                "cut at {cut}"
            );
        }

        let (mut decoder, now) = (Decoder::default(), Instant::now());
        assert!(feed(&mut decoder, b"\x1b", now).is_empty());
        assert_eq!(
            feed(&mut decoder, b"]5", now + KEY_GAP),
            [key(K::Esc, M::NONE)]
        );
        decoder.retire();
        assert_eq!(feed(&mut decoder, b"52x", now + 2 * KEY_GAP), fresh(b"52x"));
    }

    #[test]
    fn aged_read_ahead_does_not_expire_a_buffered_opener() {
        let (mut decoder, now) = (Decoder::default(), Instant::now());
        decoder.push(b"i\x1b", now);
        assert_eq!(decoder.next(now), Some(key(K::Char('i'), M::NONE)));
        let later = now + Duration::from_secs(1);
        assert_eq!(decoder.next(later), None);
        assert_eq!(
            feed(&mut decoder, b"[200~i\r\x1b[201~", later),
            [Input::Event(Event::Paste("i\r".into()))]
        );
    }

    #[test]
    fn late_non_paste_input_stays_literal_and_ordered() {
        for bytes in [
            b"[A".as_slice(),
            b"[2!",
            b"[20\x1b[A",
            b"[200\x1bS",
            b"[201~",
            b"]5522a",
            b"]99xyz",
            b"]72!",
            b"]7501\x1b[A",
            b"[?5522x",
            b"_GiX",
            b"\x1b[1;5D",
            "λ".as_bytes(),
        ] {
            let (mut decoder, now) = (Decoder::default(), Instant::now());
            assert!(feed(&mut decoder, b"\x1b", now).is_empty());
            assert_eq!(decoder.next(now + KEY_GAP), Some(key(K::Esc, M::NONE)));
            assert_eq!(
                feed(&mut decoder, bytes, now + Duration::from_secs(2)),
                fresh(bytes)
            );
        }
    }

    #[test]
    fn retiring_a_late_prefix_never_replays_old_input() {
        for tail in [b"00~i\r\x1b[201~z".as_slice(), b"z"] {
            let (mut decoder, now) = (Decoder::default(), Instant::now());
            assert!(feed(&mut decoder, b"\x1b", now).is_empty());
            assert_eq!(
                feed(&mut decoder, b"[2", now + KEY_GAP),
                [key(K::Esc, M::NONE)]
            );
            decoder.retire();
            assert_eq!(feed(&mut decoder, tail, now + KEY_GAP), fresh(b"z"));
        }
    }

    #[test]
    fn legacy_utf8_alt_and_control_follow_crossterm() {
        let (mut decoder, now) = (Decoder::default(), Instant::now());
        assert_eq!(
            feed(&mut decoder, b"\0\x08\n\r\t\x7f\x1f\x1bS\x1b\x14", now),
            [
                key(K::Char(' '), M::CONTROL),
                key(K::Char('h'), M::CONTROL),
                key(K::Char('j'), M::CONTROL),
                key(K::Enter, M::NONE),
                key(K::Tab, M::NONE),
                key(K::Backspace, M::NONE),
                key(K::Char('7'), M::CONTROL),
                key(K::Char('S'), M::ALT | M::SHIFT),
                key(K::Char('t'), M::ALT | M::CONTROL),
            ]
        );
        assert!(feed(&mut decoder, b"\x1b\xc5", now).is_empty());
        assert_eq!(
            feed(&mut decoder, b"\xbd", now + KEY_GAP),
            [key(K::Char('Ž'), M::ALT | M::SHIFT)]
        );
        assert_eq!(
            fresh(b"\xf0\x9f\xa5\xb3\xe0\x80\x80\xf4\x90\x80\x80\xc2x"),
            [key(K::Char('🥳'), M::NONE), key(K::Char('x'), M::NONE),]
        );
    }

    #[test]
    fn legacy_cursor_function_and_modify_other_keys() {
        assert_eq!(fresh(b"\x1b[A\x1bOC\x1b[1;6D\x1b[2D\x1b[Z\x1b[5~\x1b[8~\x1b[1;5P\x1b[20~\x1b[[E\x1b[27;5;13~"), [
            key(K::Up, M::NONE), key(K::Right, M::NONE), key(K::Left, M::CONTROL | M::SHIFT),
            key(K::Left, M::SHIFT), key(K::BackTab, M::SHIFT), key(K::PageUp, M::NONE), key(K::End, M::NONE),
            key(K::F(1), M::CONTROL), key(K::F(9), M::NONE), key(K::F(5), M::NONE), key(K::Enter, M::CONTROL),
        ]);
    }

    #[test]
    fn kitty_alternates_event_types_state_and_associated_text() {
        assert_eq!(fresh(b"\x1b[45:95:45;4u\x1b[97::113;1:2;97:769u\x1b[97;5:3u\x1b[3;6:3~\x1b[1;2:2A\x1b[9;2u\x1b[57422;193u\x1b[57398u\x1b[57438;57u\x1b[57449;3:3u\x1b[97;:3u\x1b[27u"), [
            key(K::Char('_'), M::ALT),
            kitty(K::Char('a'), M::NONE, Repeat, S::NONE),
            kitty(K::Char('a'), M::CONTROL, Release, S::NONE),
            kitty(K::Delete, M::SHIFT | M::CONTROL, Release, S::NONE),
            kitty(K::Up, M::SHIFT, Repeat, S::NONE),
            key(K::BackTab, M::SHIFT),
            kitty(K::PageDown, M::NONE, Press, S::KEYPAD | S::CAPS_LOCK | S::NUM_LOCK),
            key(K::F(35), M::NONE),
            key(K::Media(MediaKeyCode::LowerVolume), M::SUPER | M::HYPER | M::META),
            kitty(K::Modifier(ModifierKeyCode::RightAlt), M::ALT, Release, S::NONE),
            kitty(K::Char('a'), M::NONE, Release, S::NONE),
            key(K::Esc, M::NONE),
        ]);
    }

    #[test]
    fn lease_retirement_discards_read_ahead_without_unframing_a_tail() {
        for (first, rest) in [
            (&b"\x07\r"[..], &b""[..]),
            (b"\x07\x1b]5522;type=read", b"\rq\x1b\\"),
            (b"\x07\x1b[20", b"0~\rq\x1b[201~"),
            (b"\x07\x1b[200~draft", b"\rq\x1b[201~"),
            (b"\x07\x1b_Gi=31;", b"OK\x1b\\"),
            (b"\x07\x1b[?", b"1;2c"),
        ] {
            let mut decoder = Decoder::default();
            let now = Instant::now();
            decoder.push(first, now);
            assert!(decoder.next(now).is_some());
            decoder.retire();
            decoder.push(&[rest, b"x"].concat(), now);
            assert_eq!(
                decoder.next(now),
                Some(key(KeyCode::Char('x'), KeyModifiers::NONE))
            );
            assert!(decoder.next(now).is_none());
        }
    }

    #[test]
    fn malformed_x10_payload_does_not_type_the_remaining_coordinates() {
        let now = Instant::now();
        let mut decoder = Decoder::default();
        decoder.push(b"\x1b[M\x00q\rx", now);
        assert_eq!(
            decoder.next(now),
            Some(key(KeyCode::Char('x'), KeyModifiers::NONE))
        );
        assert!(decoder.next(now).is_none());
    }

    #[test]
    fn mouse_and_focus() {
        let mouse = |kind, column, row, modifiers| {
            Input::Event(Event::Mouse(MouseEvent {
                kind,
                column,
                row,
                modifiers,
            }))
        };
        use MouseButton::{Left, Right};
        use MouseEventKind as B;
        assert_eq!(fresh(b"\x1b[I\x1b[O\x1b[<20;301;9M\x1b[<0;5;3;m\x1b[<34;5;4M\x1b[<35;4;3M\x1b[<72;6;6M\x1b[32;20;11M\x1b[M0\x31\x38\x1b[<0;0;9M\x1b[<0;65537;9M"), [
            Input::Event(Event::FocusGained), Input::Event(Event::FocusLost),
            mouse(B::Down(Left), 300, 8, M::SHIFT | M::CONTROL), mouse(B::Up(Left), 4, 2, M::NONE),
            mouse(B::Drag(Right), 4, 3, M::NONE), mouse(B::Moved, 3, 2, M::NONE),
            mouse(B::ScrollUp, 5, 5, M::ALT), mouse(B::Down(Left), 19, 10, M::NONE),
            mouse(B::Down(Left), 16, 23, M::CONTROL),
        ]);
    }

    #[test]
    fn every_read_boundary_and_slow_unambiguous_frames() {
        let paste = "a\x1b]5522;do not parse\x07\x1b[2\x1b[201\x18λ\r\n\x1b";
        let bytes = format!("\x1b[?5522;1$y\x1b[?62;22c\x1b[>1;2;3c\x1b[?7u\x1b_Gi=31;OK\x1b\\\x1b]72;a=b\x07\x1b]99;i=1;λ\x1b\\\x1b[200~{paste}\x1b[201~\x1b[97;1:2u!").into_bytes();
        let expected = [
            Input::Reply(b"\x1b[?5522;1$y".to_vec()),
            Input::Reply(b"\x1b[?62;22c".to_vec()),
            Input::Reply(b"\x1b[>1;2;3c".to_vec()),
            Input::Reply(b"\x1b[?7u".to_vec()),
            Input::Apc(b"Gi=31;OK".to_vec()),
            Input::Osc(b"72;a=b".to_vec()),
            Input::Osc("99;i=1;λ".as_bytes().to_vec()),
            Input::Event(Event::Paste(paste.into())),
            kitty(K::Char('a'), M::NONE, Repeat, S::NONE),
            key(K::Char('!'), M::NONE),
        ];
        for cut in 0..=bytes.len() {
            let (mut decoder, now) = (Decoder::default(), Instant::now());
            let gap = if cut != 0 && decoder_is_ambiguous(&bytes[..cut]) {
                Duration::from_millis(15)
            } else {
                Duration::from_secs(2)
            };
            let mut out = feed(&mut decoder, &bytes[..cut], now);
            out.extend(feed(&mut decoder, &bytes[cut..], now + gap));
            assert_eq!(out, expected, "cut at {cut}");
            assert_eq!(decoder.wait(now + gap), None);
        }
        let (mut decoder, now) = (Decoder::default(), Instant::now());
        let actual: Vec<_> = bytes
            .iter()
            .enumerate()
            .flat_map(|(i, byte)| {
                feed(
                    &mut decoder,
                    &[*byte],
                    now + Duration::from_millis(i as u64 * 20),
                )
            })
            .collect();
        assert_eq!(actual, expected);
    }

    // An isolated ESC in an idle reader is timed. All other split points
    // should be safe even after the protocol client's transaction expired.
    fn decoder_is_ambiguous(first: &[u8]) -> bool {
        let mut probe = Decoder::default();
        feed(&mut probe, first, Instant::now());
        matches!(probe.state, State::Escape(_))
    }

    #[test]
    fn malformed_control_strings_and_cancellations_never_emit_payload_keys() {
        assert_eq!(fresh(b"\x1b]5522;bad\x1b[113u\x1b\\\x1b_Gi=31;bad\x1bq\x1b\\\x1b]99;blocked\x18a\x1b[?42;\x1ab\x1bPignored\x1b]also ignored\x1b\\c"), [
            Input::InvalidOsc, Input::InvalidOsc,
            key(K::Char('a'), M::NONE), key(K::Char('b'), M::NONE), key(K::Char('c'), M::NONE),
        ]);
        assert_eq!(
            fresh(b"\x1b]5522;bad\x1b\x07\x1b]5522;canceled\x1a\x1b]5522;next\x07"),
            [
                Input::InvalidOsc,
                Input::InvalidOsc,
                Input::Osc(b"5522;next".to_vec())
            ],
        );
        assert_eq!(fresh(b"\x1b[?5522;1x\x1b[1114112u\x1b[97;0u\x1b[97;1:9u\x1b[97;300u\x1b[?5522;fault$y\x1b\\q"), [
            // `f` is a CSI final and ends the malformed response; the rest
            // of this deliberately unframed tail is ordinary wire input.
            key(K::Char('a'), M::NONE), key(K::Char('u'), M::NONE), key(K::Char('l'), M::NONE),
            key(K::Char('t'), M::NONE), key(K::Char('$'), M::NONE), key(K::Char('y'), M::NONE), key(K::Char('q'), M::NONE),
        ]);
    }

    #[test]
    fn exact_size_bounds_and_oversize_quarantine() {
        let (mut decoder, now) = (Decoder::default(), Instant::now());
        let block = vec![b'x'; MAX_READ];
        for (open, close, limit) in [
            (b"\x1b]".as_slice(), b"\x07".as_slice(), MAX_STRING),
            (b"\x1b_".as_slice(), b"\x1b\\".as_slice(), MAX_STRING),
            (b"\x1b[200~".as_slice(), PASTE_END, MAX_PASTE),
        ] {
            for oversize in [false, true] {
                assert!(feed(&mut decoder, open, now).is_empty());
                for _ in 0..limit / MAX_READ {
                    assert!(feed(&mut decoder, &block, now).is_empty());
                }
                if oversize {
                    // Cross the size cap before injecting a would-be key, so
                    // the test cannot pass because of malformed framing alone.
                    assert!(feed(&mut decoder, b"x\x1b[113u", now).is_empty());
                    assert!(decoder.body.is_empty(), "oversize allocation released");
                }
                let out = feed(&mut decoder, &[close, b"a"].concat(), now);
                let b = vec![b'x'; limit];
                let valid = match open {
                    b"\x1b]" => Input::Osc(b),
                    b"\x1b_" => Input::Apc(b),
                    _ => Input::Event(Event::Paste(String::from_utf8(b).unwrap())),
                };
                let mut expected = Vec::new();
                if !oversize {
                    expected.push(valid);
                } else if open == b"\x1b]" {
                    expected.push(Input::InvalidOsc);
                } else if open == b"\x1b[200~" {
                    expected.push(Input::PasteRefused(PasteRefusal::TooLarge));
                }
                expected.push(key(K::Char('a'), M::NONE));
                assert_eq!(out, expected);
            }
        }
        assert!(feed(&mut decoder, b"\x1b[?", now).is_empty());
        assert!(feed(&mut decoder, &vec![b'9'; MAX_SEQUENCE * 2], now).is_empty());
        assert_eq!(
            feed(&mut decoder, b";1$y!", now),
            [key(K::Char('!'), M::NONE)]
        );
    }

    #[test]
    fn interrupted_graphics_queries_preserve_first_owner_key_without_replay() {
        let now = Instant::now();
        for partial in [b"\x1b_Gi=31;O".as_slice(), b"\x1b[?62;".as_slice()] {
            let mut decoder = Decoder::default();
            assert!(feed(&mut decoder, partial, now).is_empty());
            assert_eq!(
                feed(&mut decoder, b"iabc\r", now + Duration::from_secs(2)),
                fresh(b"iabc\r")
            );
        }
        for (partial, tail, expected) in [
            (
                b"\x1b_Gi=31;O".as_slice(),
                b"K\x1b\\".as_slice(),
                Input::Apc(b"Gi=31;OK".to_vec()),
            ),
            (
                b"\x1b_Gi=31;EI".as_slice(),
                b"NVAL: wrong id\x1b\\".as_slice(),
                Input::Apc(b"Gi=31;EINVAL: wrong id".to_vec()),
            ),
            (
                b"\x1b[?62;".as_slice(),
                b"22c".as_slice(),
                Input::Reply(b"\x1b[?62;22c".to_vec()),
            ),
        ] {
            let mut decoder = Decoder::default();
            assert!(feed(&mut decoder, partial, now).is_empty());
            assert_eq!(
                feed(&mut decoder, tail, now + Duration::from_secs(2)),
                [expected]
            );
        }
    }
}
