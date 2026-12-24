//! OSC 5522 clipboard state and OSC 52 text writes for one attached path.
//!
//! This module only builds protocol bytes and consumes complete OSC/CSI bodies;
//! the caller owns terminal I/O, paste eligibility, and draft binding. A mode
//! query never reads clipboard contents. Paste reads require a one-use grant
//! emitted by an unsolicited paste event while the caller has armed mode 5522.

use base64::{Engine as _, engine::general_purpose::STANDARD};
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

const OSC_PREFIX: &[u8] = b"5522;";
const ST: &[u8] = b"\x1b\\";
const MODE_QUERY: &[u8] = b"\x1b[?5522$p";
const MODE_ENABLE: &[u8] = b"\x1b[?5522h";
const MODE_DISABLE: &[u8] = b"\x1b[?5522l";
const PASTE_EVENT_NAME_B64: &[u8] = b"UGFzdGUgZXZlbnQ="; // "Paste event"
const MIME_LIST_MARKER: &[u8] = b".";
#[cfg(test)]
const MIME_LIST_MARKER_B64: &str = "Lg==";
const DATA_CHUNK_BYTES: usize = 4096;
const WRITE_DATA_CHUNK_BYTES: usize = 4095;
const MAX_OSC_BODY_BYTES: usize = 16 * 1024;
const MAX_MIME_LIST_BYTES: usize = 16 * 1024;
const MAX_MIME_COUNT: usize = 64;
const MAX_MIME_NAME_BYTES: usize = 256;
const MAX_READ_BYTES: usize = 16 * 1024 * 1024;
const MAX_WRITE_TEXT_BYTES: usize = 8 * 1024 * 1024;
const MAX_PASSWORD_B64_BYTES: usize = 512;
const MAX_PASSWORD_BYTES: usize = 256;
const MAX_TRANSACTION_TIMEOUT: Duration = Duration::from_secs(30);
pub(super) const MODE_QUERY_WAIT: Duration = Duration::from_secs(2);
const MAX_MODE_QUERY_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_PASTE_EVENT_TIME: Duration = Duration::from_secs(5);

static NEXT_REQUEST_ID: AtomicU64 = AtomicU64::new(1);

/// The state observed or locally requested for DEC private mode 5522.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ClipboardMode {
    /// No matching DECRPM response has been observed for this terminal path.
    Unverified,
    /// A DECRQM query is outstanding.
    Querying,
    /// The mode query expired on this path (distinct from no acquisition).
    TimedOut,
    /// Permanently set: use OSC 5522 for writes, but don't arm paste events.
    Permanent,
    /// Mode 5522 is supported and is currently reset.
    SupportedDisabled,
    /// Mode 5522 is supported and is currently set (or has been locally set).
    SupportedEnabled,
    /// DECRPM reported the mode unsupported.
    Unsupported,
    /// A DECRPM response was present but did not have a recognized status.
    Unknown,
}

/// A representation supported by the bounded clipboard reader.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ClipboardMime {
    TextPlain,
    Png,
    Jpeg,
}

impl ClipboardMime {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::TextPlain => "text/plain",
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
        }
    }

    fn from_protocol(value: &str) -> Option<Self> {
        if value.eq_ignore_ascii_case("text/plain") {
            Some(Self::TextPlain)
        } else if value.eq_ignore_ascii_case("image/png") {
            Some(Self::Png)
        } else if value.eq_ignore_ascii_case("image/jpeg") {
            Some(Self::Jpeg)
        } else {
            None
        }
    }
}

/// Bytes returned for the one MIME type explicitly selected from a paste offer.
///
/// Intentionally does not implement `Debug`: clipboard content should not be
/// accidentally written to logs by formatting a completion.
pub enum ClipboardData {
    Text(String),
    Png(Vec<u8>),
    Jpeg(Vec<u8>),
}

/// A protocol-level result for one clipboard action.
///
/// Failures are kept as a nested error so a denied operation cannot be
/// confused with a completed copy or a valid empty read.
pub enum ClipboardResult {
    Copied,
    Read(ClipboardData),
    Failed(ClipboardError),
}

/// A safe-to-display reason an OSC clipboard action could not complete.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ClipboardError {
    Unsupported,
    Unverified,
    Denied,
    Busy,
    Io,
    InvalidData,
    InvalidUtf8,
    TooLarge,
    UnsupportedMime,
    StaleGrant,
    TimedOut,
    Cancelled,
    InvalidTimeout,
    IdExhausted,
    Protocol,
}

impl fmt::Display for ClipboardError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Unsupported => "clipboard protocol is unsupported",
            Self::Unverified => "clipboard capability is not verified",
            Self::Denied => "clipboard access was denied",
            Self::Busy => "another clipboard operation is in progress",
            Self::Io => "terminal clipboard I/O failed",
            Self::InvalidData => "terminal returned invalid clipboard data",
            Self::InvalidUtf8 => "clipboard text is not valid UTF-8",
            Self::TooLarge => "clipboard data exceeds the supported size limit",
            Self::UnsupportedMime => "clipboard MIME type is not supported",
            Self::StaleGrant => "paste grant is no longer valid",
            Self::TimedOut => "clipboard operation timed out",
            Self::Cancelled => "clipboard operation was cancelled",
            Self::InvalidTimeout => "clipboard timeout must be positive",
            Self::IdExhausted => "clipboard request ID space is exhausted",
            Self::Protocol => "terminal returned an unexpected clipboard response",
        })
    }
}

impl std::error::Error for ClipboardError {}

/// Per-action ID included in OSC 5522 and echoed by the terminal.
#[derive(Clone, Eq, Hash, PartialEq)]
pub struct ClipboardId(String);

impl ClipboardId {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for ClipboardId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("ClipboardId").field(&self.0).finish()
    }
}

impl fmt::Display for ClipboardId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Clipboard location carried by a paste event. The primary selection is kept
/// distinct from the ordinary system clipboard when the terminal marks it so.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ClipboardLocation {
    Clipboard,
    Primary,
}

/// A one-use permission to redeem one offered MIME type from a real paste event.
///
/// It deliberately has no `Debug` implementation and is not cloneable. The
/// encoded one-time password is zeroed on drop and is not retained by the
/// engine after a read request is built.
pub struct PasteGrant {
    generation: u64,
    password_b64: Vec<u8>,
    offered: Vec<ClipboardMime>,
    location: ClipboardLocation,
}

impl PasteGrant {
    /// Whether this user-triggered offer contained the requested supported MIME.
    pub fn offers(&self, mime: ClipboardMime) -> bool {
        self.offered.contains(&mime)
    }
}

impl Drop for PasteGrant {
    fn drop(&mut self) {
        self.password_b64.fill(0);
    }
}

/// A bounded serialized request. `bytes` is not `Debug`-formatted because a
/// read request includes the one-time paste password and a write carries text.
pub struct ClipboardAction {
    pub id: ClipboardId,
    pub bytes: Vec<u8>,
}

impl Drop for ClipboardAction {
    fn drop(&mut self) {
        self.bytes.fill(0);
    }
}

/// Choose once, before sending anything. OSC 52 has no transaction or reply.
pub enum TextWrite {
    AwaitMode,
    Osc52(Vec<u8>),
    Osc5522(ClipboardAction),
}

/// A single completed event emitted by [`ClipboardEngine::on_osc_body`],
/// [`ClipboardEngine::cancel`], [`ClipboardEngine::expire`], or `reset`.
pub enum ClipboardEvent {
    Paste(PasteGrant),
    Completed {
        id: ClipboardId,
        result: ClipboardResult,
    },
}

/// OSC 5522 protocol state for one terminal attachment.
///
/// This type never reads from or writes to a tty. Its caller serializes the
/// returned bytes through the owning terminal writer and routes complete OSC
/// bodies and CSI replies from the shared reader.
pub struct ClipboardEngine {
    mode: ClipboardMode,
    paste_mode_armed: bool,
    mode_query_deadline: Option<Instant>,
    generation: u64,
    active: Option<ActiveAction>,
    paste_event: Option<PasteEventState>,
}

impl Default for ClipboardEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl ClipboardEngine {
    pub fn new() -> Self {
        Self {
            mode: ClipboardMode::Unverified,
            paste_mode_armed: false,
            mode_query_deadline: None,
            generation: 0,
            active: None,
            paste_event: None,
        }
    }

    pub const fn mode(&self) -> ClipboardMode {
        self.mode
    }

    /// Query DEC private mode 5522 support/state. This does not read clipboard
    /// contents or trigger a clipboard permission prompt.
    pub fn query_mode(
        &mut self,
        now: Instant,
        timeout: Duration,
    ) -> Result<Vec<u8>, ClipboardError> {
        if self.active.is_some() || self.mode_query_deadline.is_some() {
            return Err(ClipboardError::Busy);
        }
        if self.paste_mode_armed {
            return Err(ClipboardError::Busy);
        }
        self.mode_query_deadline = Some(deadline(now, timeout, MAX_MODE_QUERY_TIMEOUT)?);
        self.mode = ClipboardMode::Querying;
        self.paste_event = None;
        self.invalidate_grants();
        Ok(MODE_QUERY.to_vec())
    }

    /// Consume a complete raw CSI reply from the shared reader. Only a matching
    /// DECRPM reply can establish mode support; other replies return `None`.
    pub fn on_reply(&mut self, raw_csi: &[u8], now: Instant) -> Option<ClipboardMode> {
        let status = parse_mode_reply(raw_csi)?;
        // The terminal read may straddle the last event-loop expiry tick.
        self.expire_mode(now);
        self.mode_query_deadline?;
        self.mode_query_deadline = None;
        self.mode = match status {
            0 | 4 => ClipboardMode::Unsupported,
            1 => ClipboardMode::SupportedEnabled,
            2 => ClipboardMode::SupportedDisabled,
            3 => ClipboardMode::Permanent,
            _ => ClipboardMode::Unknown,
        };
        self.paste_event = None;
        Some(self.mode)
    }

    /// Set or reset private mode 5522. Enabling is permitted only after a
    /// matching DECRPM established support. The caller must call this only for
    /// an eligible Insert route; resetting invalidates any unredeemed grant.
    ///
    /// A terminal emits no acknowledgement for DECSET/DECRST. This records the
    /// requested local state, not proof that a relay delivered the bytes.
    pub fn set_paste_events(&mut self, enabled: bool) -> Result<Vec<u8>, ClipboardError> {
        if enabled {
            if self.active.is_some() || self.mode_query_deadline.is_some() {
                return Err(ClipboardError::Busy);
            }
            match self.mode {
                ClipboardMode::SupportedDisabled | ClipboardMode::SupportedEnabled => {}
                ClipboardMode::Unsupported => return Err(ClipboardError::Unsupported),
                ClipboardMode::Querying
                | ClipboardMode::Unverified
                | ClipboardMode::TimedOut
                | ClipboardMode::Permanent
                | ClipboardMode::Unknown => {
                    return Err(ClipboardError::Unverified);
                }
            }
            self.invalidate_grants();
            self.paste_event = None;
            self.mode = ClipboardMode::SupportedEnabled;
            self.paste_mode_armed = true;
            Ok(MODE_ENABLE.to_vec())
        } else {
            self.mode_query_deadline = None;
            if self.mode == ClipboardMode::Querying {
                self.mode = ClipboardMode::Unverified;
            }
            self.invalidate_grants();
            self.paste_event = None;
            self.paste_mode_armed = false;
            if matches!(
                self.mode,
                ClipboardMode::SupportedDisabled | ClipboardMode::SupportedEnabled
            ) {
                self.mode = ClipboardMode::SupportedDisabled;
            }
            Ok(MODE_DISABLE.to_vec())
        }
    }

    /// Request exactly one representation offered by a user-triggered paste.
    /// The grant is consumed even on failure and is never stored in pending
    /// transaction state. `name=Paste event` is always sent with the one-time
    /// password as required by OSC 5522.
    pub fn read(
        &mut self,
        grant: PasteGrant,
        mime: ClipboardMime,
        now: Instant,
        timeout: Duration,
    ) -> Result<ClipboardAction, ClipboardError> {
        if self.active.is_some() {
            return Err(ClipboardError::Busy);
        }
        if !self.paste_mode_armed || self.mode != ClipboardMode::SupportedEnabled {
            return Err(ClipboardError::Unverified);
        }
        if grant.generation != self.generation {
            return Err(ClipboardError::StaleGrant);
        }
        if !grant.offers(mime) {
            return Err(ClipboardError::UnsupportedMime);
        }
        let deadline = deadline(now, timeout, MAX_TRANSACTION_TIMEOUT)?;
        let id = next_id()?;
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"\x1b]5522;type=read:");
        if grant.location == ClipboardLocation::Primary {
            bytes.extend_from_slice(b"loc=primary:");
        }
        bytes.extend_from_slice(b"pw=");
        bytes.extend_from_slice(&grant.password_b64);
        bytes.extend_from_slice(b":name=");
        bytes.extend_from_slice(PASTE_EVENT_NAME_B64);
        bytes.extend_from_slice(b":id=");
        bytes.extend_from_slice(id.as_str().as_bytes());
        bytes.push(b';');
        bytes.extend_from_slice(STANDARD.encode(mime.as_str()).as_bytes());
        bytes.extend_from_slice(ST);

        self.active = Some(ActiveAction {
            id: id.clone(),
            deadline,
            kind: ActiveKind::Read {
                mime,
                data: Vec::new(),
                saw_ok: false,
                saw_data: false,
            },
        });
        Ok(ClipboardAction { id, bytes })
    }

    /// A missing capability reply permits a text fallback, a failed write
    /// never does. Bound the entire UTF-8 payload even while waiting for mode.
    pub fn write_text(
        &mut self,
        text: &str,
        now: Instant,
        timeout: Duration,
    ) -> Result<TextWrite, ClipboardError> {
        if self.active.is_some() {
            return Err(ClipboardError::Busy);
        }
        if text.len() > MAX_WRITE_TEXT_BYTES {
            return Err(ClipboardError::TooLarge);
        }
        match self.mode {
            ClipboardMode::Unverified => return Err(ClipboardError::Unverified),
            ClipboardMode::Querying => return Ok(TextWrite::AwaitMode),
            ClipboardMode::Unsupported | ClipboardMode::TimedOut | ClipboardMode::Unknown => {
                // One complete frame. Never split a write into clipboard replacements.
                let mut frame = String::from("\x1b]52;c;");
                STANDARD.encode_string(text.as_bytes(), &mut frame);
                frame.push('\x07');
                return Ok(TextWrite::Osc52(frame.into_bytes()));
            }
            ClipboardMode::SupportedDisabled
            | ClipboardMode::SupportedEnabled
            | ClipboardMode::Permanent => {}
        }
        let deadline = deadline(now, timeout, MAX_TRANSACTION_TIMEOUT)?;
        let id = next_id()?;
        let mut bytes = Vec::with_capacity(text.len().saturating_mul(2).saturating_add(128));
        bytes.extend_from_slice(b"\x1b]5522;type=write:id=");
        bytes.extend_from_slice(id.as_str().as_bytes());
        bytes.extend_from_slice(ST);

        if text.is_empty() {
            bytes.extend_from_slice(b"\x1b]5522;type=wdata:mime=dGV4dC9wbGFpbg==;");
            bytes.extend_from_slice(ST);
        } else {
            // Every non-final raw chunk must be a multiple of three bytes so
            // its base64 has no padding inside the concatenated MIME stream.
            for chunk in text.as_bytes().chunks(WRITE_DATA_CHUNK_BYTES) {
                bytes.extend_from_slice(b"\x1b]5522;type=wdata:mime=dGV4dC9wbGFpbg==;");
                bytes.extend_from_slice(STANDARD.encode(chunk).as_bytes());
                bytes.extend_from_slice(ST);
            }
        }
        bytes.extend_from_slice(b"\x1b]5522;type=wdata");
        bytes.extend_from_slice(ST);
        self.active = Some(ActiveAction {
            id: id.clone(),
            deadline,
            kind: ActiveKind::Write,
        });
        Ok(TextWrite::Osc5522(ClipboardAction { id, bytes }))
    }

    /// Handle one complete OSC body delivered by the shared terminal reader.
    /// The body excludes `ESC ]` and BEL/ST. Unrelated OSC bodies are ignored.
    /// A paste grant is emitted once, only after its unsolicited MIME-list
    /// sequence completes and only while this engine has armed mode 5522.
    pub fn on_osc_body(&mut self, body: &[u8], now: Instant) -> Option<ClipboardEvent> {
        if self
            .active
            .as_ref()
            .is_some_and(|active| now >= active.deadline)
        {
            self.discard_offer();
            let active = self.active.take()?;
            return Some(completed(
                active.id,
                ClipboardResult::Failed(ClipboardError::TimedOut),
            ));
        }
        if !is_osc_5522_body(body) {
            return None;
        }
        let Some(packet) = parse_packet(body) else {
            return self.invalid_osc(ClipboardError::InvalidData);
        };
        if packet.status.is_none() {
            return self.invalid_osc(ClipboardError::InvalidData);
        }
        if packet.id.is_some() {
            return self.handle_transaction_packet(packet);
        }
        if packet.kind != "read" {
            return self.invalid_osc(ClipboardError::Protocol);
        }
        if self.mode == ClipboardMode::Permanent {
            // Paste traffic can arrive even though we never armed or requested
            // it. It is neither a grant nor a reply to an outstanding write.
            return None;
        }
        self.handle_paste_packet(packet, now)
    }

    /// Discard an incomplete paste offer and invalidate any unredeemed grant.
    /// Call on draft/recipient changes without toggling terminal mode 5522.
    pub fn discard_offer(&mut self) {
        self.paste_event = None;
        self.invalidate_grants();
    }

    /// Cancel a local transaction. OSC 5522 has no cancellation packet, so the
    /// engine drops the ID and ignores any later response; it never retries.
    pub fn cancel(&mut self, id: &ClipboardId) -> Option<ClipboardEvent> {
        if self.active.as_ref().is_none_or(|active| active.id != *id) {
            return None;
        }
        let active = self.active.take()?;
        Some(completed(
            active.id,
            ClipboardResult::Failed(ClipboardError::Cancelled),
        ))
    }

    fn expire_mode(&mut self, now: Instant) {
        if self
            .mode_query_deadline
            .is_some_and(|deadline| now >= deadline)
        {
            self.mode_query_deadline = None;
            self.mode = ClipboardMode::TimedOut;
        }
    }

    /// Expire transactions and incomplete paste offers. Timeouts are bounded
    /// at creation; a late OSC response cannot complete a later action because
    /// request IDs are never reused within this process.
    pub fn expire(&mut self, now: Instant) -> Vec<ClipboardEvent> {
        self.expire_mode(now);
        if self
            .paste_event
            .as_ref()
            .is_some_and(|event| now >= event.deadline)
        {
            self.paste_event = None;
        }
        let timed_out = self
            .active
            .as_ref()
            .is_some_and(|active| now >= active.deadline);
        if timed_out {
            self.discard_offer();
            let active = self.active.take().expect("checked active transaction");
            return vec![completed(
                active.id,
                ClipboardResult::Failed(ClipboardError::TimedOut),
            )];
        }
        Vec::new()
    }

    /// Clear negotiation, grants, incomplete events, and pending actions for a
    /// terminal-path reset/handoff. Send `set_paste_events(false)` first when
    /// this path may have enabled mode 5522.
    pub fn reset(&mut self) -> Vec<ClipboardEvent> {
        self.invalidate_grants();
        self.mode = ClipboardMode::Unverified;
        self.paste_mode_armed = false;
        self.mode_query_deadline = None;
        self.paste_event = None;
        self.active
            .take()
            .map(|active| {
                vec![completed(
                    active.id,
                    ClipboardResult::Failed(ClipboardError::Cancelled),
                )]
            })
            .unwrap_or_default()
    }

    fn handle_transaction_packet(&mut self, packet: Packet<'_>) -> Option<ClipboardEvent> {
        let mut active = self.active.take()?;
        if packet.id != Some(active.id.as_str()) {
            self.active = Some(active);
            return None;
        }
        match process_transaction_packet(&mut active.kind, packet) {
            Some(result) => Some(completed(active.id, result)),
            None => {
                self.active = Some(active);
                None
            }
        }
    }

    fn finish_active(&mut self, result: ClipboardResult) -> Option<ClipboardEvent> {
        let active = self.active.take()?;
        Some(completed(active.id, result))
    }

    fn invalid_osc(&mut self, error: ClipboardError) -> Option<ClipboardEvent> {
        self.discard_offer();
        self.finish_active(ClipboardResult::Failed(error))
    }

    fn handle_paste_packet(&mut self, packet: Packet<'_>, now: Instant) -> Option<ClipboardEvent> {
        if !self.paste_mode_armed || packet.kind != "read" {
            return self.invalid_osc(ClipboardError::InvalidData);
        }
        if self
            .paste_event
            .as_ref()
            .is_some_and(|event| now >= event.deadline)
        {
            self.paste_event = None;
        }
        let Some(status) = packet.status else {
            return self.invalid_osc(ClipboardError::InvalidData);
        };
        match status {
            "OK" => {
                if !packet.payload.is_empty() {
                    return self.invalid_osc(ClipboardError::InvalidData);
                }
                let location = match packet.location {
                    None => ClipboardLocation::Clipboard,
                    Some("primary") => ClipboardLocation::Primary,
                    Some(_) => return self.invalid_osc(ClipboardError::InvalidData),
                };
                let Some(deadline) = now.checked_add(MAX_PASTE_EVENT_TIME) else {
                    return self.invalid_osc(ClipboardError::InvalidData);
                };
                let mut event = PasteEventState {
                    deadline,
                    password_b64: None,
                    mime_list: Vec::new(),
                    saw_mime_list: false,
                    location,
                    grantable: self.active.is_none(),
                };
                if !event.accept_password(packet.password) {
                    return self.invalid_osc(ClipboardError::InvalidData);
                }
                self.paste_event = Some(event);
                None
            }
            "DATA" => {
                let Some(mut event) = self.paste_event.take() else {
                    return self.invalid_osc(ClipboardError::InvalidData);
                };
                if packet.location.is_some() || !event.accept_password(packet.password) {
                    return self.invalid_osc(ClipboardError::InvalidData);
                }
                let Some(encoded_mime) = packet.mime else {
                    return self.invalid_osc(ClipboardError::InvalidData);
                };
                let Ok(decoded_mime) = STANDARD.decode(encoded_mime) else {
                    return self.invalid_osc(ClipboardError::InvalidData);
                };
                if decoded_mime != MIME_LIST_MARKER {
                    return self.invalid_osc(ClipboardError::InvalidData);
                }
                if packet.payload.len() > max_encoded_chunk_len() {
                    return self.invalid_osc(ClipboardError::TooLarge);
                }
                let Ok(chunk) = STANDARD.decode(packet.payload) else {
                    return self.invalid_osc(ClipboardError::InvalidData);
                };
                if chunk.len() > DATA_CHUNK_BYTES
                    || event.mime_list.len().saturating_add(chunk.len()) > MAX_MIME_LIST_BYTES
                {
                    return self.invalid_osc(ClipboardError::TooLarge);
                }
                event.mime_list.extend_from_slice(&chunk);
                event.saw_mime_list = true;
                self.paste_event = Some(event);
                None
            }
            "DONE" => {
                let Some(mut event) = self.paste_event.take() else {
                    return self.invalid_osc(ClipboardError::InvalidData);
                };
                if packet.location.is_some()
                    || !packet.payload.is_empty()
                    || !event.accept_password(packet.password)
                    || !event.saw_mime_list
                {
                    return self.invalid_osc(ClipboardError::InvalidData);
                }
                let Some(offered) = parse_mime_list(&event.mime_list) else {
                    return self.invalid_osc(ClipboardError::InvalidData);
                };
                let Some(password_b64) = event.password_b64.take() else {
                    return self.invalid_osc(ClipboardError::InvalidData);
                };
                if !event.grantable || self.active.is_some() {
                    return None;
                }
                Some(ClipboardEvent::Paste(PasteGrant {
                    generation: self.generation,
                    password_b64,
                    offered,
                    location: event.location,
                }))
            }
            other => self.invalid_osc(error_for_status(other).unwrap_or(ClipboardError::Protocol)),
        }
    }

    fn invalidate_grants(&mut self) {
        self.generation = self.generation.wrapping_add(1);
    }
}

struct ActiveAction {
    id: ClipboardId,
    deadline: Instant,
    kind: ActiveKind,
}

enum ActiveKind {
    Write,
    Read {
        mime: ClipboardMime,
        data: Vec<u8>,
        saw_ok: bool,
        saw_data: bool,
    },
}

struct PasteEventState {
    deadline: Instant,
    password_b64: Option<Vec<u8>>,
    mime_list: Vec<u8>,
    saw_mime_list: bool,
    location: ClipboardLocation,
    grantable: bool,
}

impl PasteEventState {
    fn accept_password(&mut self, candidate: Option<&str>) -> bool {
        let Some(candidate) = candidate else {
            return false;
        };
        if !valid_password(candidate) {
            return false;
        }
        match &self.password_b64 {
            Some(existing) => existing.as_slice() == candidate.as_bytes(),
            None => {
                self.password_b64 = Some(candidate.as_bytes().to_vec());
                true
            }
        }
    }
}

impl Drop for PasteEventState {
    fn drop(&mut self) {
        if let Some(password) = &mut self.password_b64 {
            password.fill(0);
        }
    }
}

#[derive(Clone, Copy)]
struct Packet<'a> {
    kind: &'a str,
    status: Option<&'a str>,
    id: Option<&'a str>,
    mime: Option<&'a str>,
    password: Option<&'a str>,
    location: Option<&'a str>,
    payload: &'a [u8],
}

fn is_osc_5522_body(body: &[u8]) -> bool {
    (body.len() >= 3 && OSC_PREFIX.starts_with(body)) || body.starts_with(OSC_PREFIX)
}

fn process_transaction_packet(
    kind: &mut ActiveKind,
    packet: Packet<'_>,
) -> Option<ClipboardResult> {
    let Some(status) = packet.status else {
        return Some(ClipboardResult::Failed(ClipboardError::Protocol));
    };
    match kind {
        ActiveKind::Write => {
            if packet.kind != "write" {
                return Some(ClipboardResult::Failed(ClipboardError::Protocol));
            }
            match status {
                "DONE" => Some(ClipboardResult::Copied),
                other => Some(ClipboardResult::Failed(
                    error_for_status(other).unwrap_or(ClipboardError::Protocol),
                )),
            }
        }
        ActiveKind::Read {
            mime,
            data,
            saw_ok,
            saw_data,
        } => {
            if packet.kind != "read" {
                return Some(ClipboardResult::Failed(ClipboardError::Protocol));
            }
            match status {
                "OK" if !*saw_ok && packet.payload.is_empty() => {
                    *saw_ok = true;
                    None
                }
                "DATA" if *saw_ok => {
                    let Some(encoded_mime) = packet.mime else {
                        return Some(ClipboardResult::Failed(ClipboardError::InvalidData));
                    };
                    let Ok(decoded_mime) = STANDARD.decode(encoded_mime) else {
                        return Some(ClipboardResult::Failed(ClipboardError::InvalidData));
                    };
                    let Ok(decoded_mime) = std::str::from_utf8(&decoded_mime) else {
                        return Some(ClipboardResult::Failed(ClipboardError::InvalidData));
                    };
                    if !decoded_mime.eq_ignore_ascii_case(mime.as_str()) {
                        return Some(ClipboardResult::Failed(ClipboardError::InvalidData));
                    }
                    if packet.payload.len() > max_encoded_chunk_len() {
                        return Some(ClipboardResult::Failed(ClipboardError::TooLarge));
                    }
                    let decoded = match STANDARD.decode(packet.payload) {
                        Ok(decoded) if decoded.len() <= DATA_CHUNK_BYTES => decoded,
                        Ok(_) => return Some(ClipboardResult::Failed(ClipboardError::TooLarge)),
                        Err(_) => {
                            return Some(ClipboardResult::Failed(ClipboardError::InvalidData));
                        }
                    };
                    if data.len().saturating_add(decoded.len()) > MAX_READ_BYTES {
                        return Some(ClipboardResult::Failed(ClipboardError::TooLarge));
                    }
                    data.extend_from_slice(&decoded);
                    *saw_data = true;
                    None
                }
                "DONE" if *saw_ok && *saw_data && packet.payload.is_empty() => {
                    let data = std::mem::take(data);
                    let value = match mime {
                        ClipboardMime::TextPlain => match String::from_utf8(data) {
                            Ok(text) => ClipboardData::Text(text),
                            Err(_) => {
                                return Some(ClipboardResult::Failed(ClipboardError::InvalidUtf8));
                            }
                        },
                        ClipboardMime::Png => ClipboardData::Png(data),
                        ClipboardMime::Jpeg => ClipboardData::Jpeg(data),
                    };
                    Some(ClipboardResult::Read(value))
                }
                other => Some(ClipboardResult::Failed(
                    error_for_status(other).unwrap_or(ClipboardError::Protocol),
                )),
            }
        }
    }
}

fn parse_packet(body: &[u8]) -> Option<Packet<'_>> {
    if body.len() > MAX_OSC_BODY_BYTES || !body.starts_with(OSC_PREFIX) {
        return None;
    }
    let rest = &body[OSC_PREFIX.len()..];
    let (metadata, payload) = match rest.iter().position(|byte| *byte == b';') {
        Some(separator) => (&rest[..separator], &rest[separator + 1..]),
        None => (rest, &[][..]),
    };
    let metadata = std::str::from_utf8(metadata).ok()?;
    let mut kind = None;
    let mut status = None;
    let mut id = None;
    let mut mime = None;
    let mut password = None;
    let mut location = None;
    for field in metadata.split(':') {
        let (key, value) = field.split_once('=')?;
        if key.is_empty() || value.is_empty() {
            return None;
        }
        let slot = match key {
            "type" => &mut kind,
            "status" => &mut status,
            "id" => &mut id,
            "mime" => &mut mime,
            "pw" => &mut password,
            "loc" => &mut location,
            _ => continue,
        };
        if slot.is_some() {
            return None;
        }
        *slot = Some(value);
    }
    let kind = kind?;
    if id.is_some_and(|id| !valid_id(id)) {
        return None;
    }
    Some(Packet {
        kind,
        status,
        id,
        mime,
        password,
        location,
        payload,
    })
}

fn parse_mode_reply(bytes: &[u8]) -> Option<u32> {
    const PREFIX: &[u8] = b"\x1b[?5522;";
    const SUFFIX: &[u8] = b"$y";
    if !bytes.starts_with(PREFIX) || !bytes.ends_with(SUFFIX) {
        return None;
    }
    let status = std::str::from_utf8(&bytes[PREFIX.len()..bytes.len() - SUFFIX.len()]).ok()?;
    if status.is_empty() || !status.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    status.parse().ok()
}

fn parse_mime_list(bytes: &[u8]) -> Option<Vec<ClipboardMime>> {
    if bytes.len() > MAX_MIME_LIST_BYTES {
        return None;
    }
    let list = std::str::from_utf8(bytes).ok()?;
    let mut offered = Vec::new();
    for value in list.split_ascii_whitespace() {
        if value.len() > MAX_MIME_NAME_BYTES {
            continue;
        }
        if let Some(mime) = ClipboardMime::from_protocol(value)
            && !offered.contains(&mime)
        {
            if offered.len() == MAX_MIME_COUNT {
                return None;
            }
            offered.push(mime);
        }
    }
    Some(offered)
}

fn valid_password(password_b64: &str) -> bool {
    if password_b64.is_empty() || password_b64.len() > MAX_PASSWORD_B64_BYTES {
        return false;
    }
    let Ok(password) = STANDARD.decode(password_b64) else {
        return false;
    };
    !password.is_empty()
        && password.len() <= MAX_PASSWORD_BYTES
        && std::str::from_utf8(&password).is_ok()
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'+' | b'.'))
}

fn error_for_status(status: &str) -> Option<ClipboardError> {
    match status {
        "EPERM" => Some(ClipboardError::Denied),
        "ENOSYS" => Some(ClipboardError::Unsupported),
        "EBUSY" => Some(ClipboardError::Busy),
        "EIO" => Some(ClipboardError::Io),
        "EINVAL" => Some(ClipboardError::InvalidData),
        "EFBIG" => Some(ClipboardError::TooLarge),
        _ => None,
    }
}

fn deadline(now: Instant, timeout: Duration, maximum: Duration) -> Result<Instant, ClipboardError> {
    if timeout.is_zero() {
        return Err(ClipboardError::InvalidTimeout);
    }
    now.checked_add(timeout.min(maximum))
        .ok_or(ClipboardError::InvalidTimeout)
}

fn next_id() -> Result<ClipboardId, ClipboardError> {
    let sequence = NEXT_REQUEST_ID
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
            current.checked_add(1)
        })
        .map_err(|_| ClipboardError::IdExhausted)?;
    Ok(ClipboardId(format!("d{sequence}")))
}

fn max_encoded_chunk_len() -> usize {
    DATA_CHUNK_BYTES.div_ceil(3) * 4
}

fn completed(id: ClipboardId, result: ClipboardResult) -> ClipboardEvent {
    ClipboardEvent::Completed { id, result }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_engine(now: Instant) -> ClipboardEngine {
        let mut engine = ClipboardEngine::new();
        let query = engine.query_mode(now, Duration::from_secs(1)).unwrap();
        assert_eq!(&query, MODE_QUERY);
        assert_eq!(
            engine.on_reply(b"\x1b[?5522;2$y", now),
            Some(ClipboardMode::SupportedDisabled)
        );
        engine
    }

    fn enabled_engine(now: Instant) -> ClipboardEngine {
        let mut engine = test_engine(now);
        assert_eq!(engine.set_paste_events(true).unwrap(), MODE_ENABLE);
        engine
    }

    fn offer(engine: &mut ClipboardEngine, now: Instant, location: Option<&str>) -> PasteGrant {
        offer_mimes(engine, now, location, b"text/plain image/png image/jpeg\n")
    }

    fn offer_mimes(
        engine: &mut ClipboardEngine,
        now: Instant,
        location: Option<&str>,
        mime_list: &[u8],
    ) -> PasteGrant {
        let password = STANDARD.encode(b"paste-event-token");
        let location = location
            .map(|value| format!(":loc={value}"))
            .unwrap_or_default();
        let ok = format!("5522;type=read:status=OK:pw={password}{location}");
        assert!(engine.on_osc_body(ok.as_bytes(), now).is_none());

        let mime_list = STANDARD.encode(mime_list);
        let data = format!(
            "5522;type=read:status=DATA:mime={MIME_LIST_MARKER_B64}:pw={password};{mime_list}"
        );
        assert!(engine.on_osc_body(data.as_bytes(), now).is_none());

        let done = format!("5522;type=read:status=DONE:pw={password}");
        match engine.on_osc_body(done.as_bytes(), now) {
            Some(ClipboardEvent::Paste(grant)) => grant,
            _ => panic!("complete paste offer should produce one grant"),
        }
    }

    fn finish_read(
        engine: &mut ClipboardEngine,
        action: &ClipboardAction,
        mime: ClipboardMime,
        data: &[u8],
        now: Instant,
    ) -> Option<ClipboardEvent> {
        let ok = format!("5522;type=read:status=OK:id={}", action.id);
        assert!(engine.on_osc_body(ok.as_bytes(), now).is_none());
        let encoded_mime = STANDARD.encode(mime.as_str());
        if data.is_empty() {
            let chunk = format!(
                "5522;type=read:status=DATA:mime={encoded_mime}:id={};",
                action.id
            );
            assert!(engine.on_osc_body(chunk.as_bytes(), now).is_none());
        } else {
            for data_chunk in data.chunks(DATA_CHUNK_BYTES) {
                let encoded_data = STANDARD.encode(data_chunk);
                let chunk = format!(
                    "5522;type=read:status=DATA:mime={encoded_mime}:id={};{encoded_data}",
                    action.id
                );
                assert!(engine.on_osc_body(chunk.as_bytes(), now).is_none());
            }
        }
        let done = format!("5522;type=read:status=DONE:id={}", action.id);
        engine.on_osc_body(done.as_bytes(), now)
    }

    fn write_payloads(bytes: &[u8]) -> Vec<Vec<u8>> {
        let marker = b"\x1b]5522;type=wdata:mime=dGV4dC9wbGFpbg==;";
        let mut result = Vec::new();
        let mut offset = 0;
        while offset < bytes.len() {
            let Some(relative) = bytes[offset..]
                .windows(marker.len())
                .position(|window| window == marker)
            else {
                break;
            };
            let start = offset + relative + marker.len();
            let end = start
                + bytes[start..]
                    .windows(ST.len())
                    .position(|window| window == ST)
                    .expect("each wdata packet has a string terminator");
            result.push(bytes[start..end].to_vec());
            offset = end + ST.len();
        }
        result
    }

    impl TextWrite {
        fn tracked(self) -> ClipboardAction {
            let Self::Osc5522(action) = self else {
                panic!("expected an OSC 5522 transaction");
            };
            action
        }
    }

    #[test]
    fn mode_probe_is_decrqm_only_and_requires_a_matching_reply() {
        let now = Instant::now();
        let mut engine = ClipboardEngine::new();
        assert_eq!(engine.mode(), ClipboardMode::Unverified);
        let query = engine.query_mode(now, Duration::from_secs(1)).unwrap();
        assert_eq!(&query, b"\x1b[?5522$p");
        assert_eq!(engine.mode(), ClipboardMode::Querying);
        assert_eq!(
            engine.on_reply(b"\x1b[?5521;2$y", now),
            None,
            "other DECRPM replies are not capability evidence"
        );
        assert_eq!(
            engine.on_reply(b"\x1b[?5522;2$y", now),
            Some(ClipboardMode::SupportedDisabled)
        );
        assert_eq!(engine.set_paste_events(true).unwrap(), MODE_ENABLE);
        assert_eq!(engine.mode(), ClipboardMode::SupportedEnabled);
    }

    #[test]
    fn unsupported_unknown_and_expired_handshakes_stay_distinct() {
        for status in [0, 4] {
            let now = Instant::now();
            let mut engine = ClipboardEngine::new();
            engine.query_mode(now, Duration::from_secs(1)).unwrap();
            let response = format!("\x1b[?5522;{status}$y");
            assert_eq!(
                engine.on_reply(response.as_bytes(), now),
                Some(ClipboardMode::Unsupported)
            );
            let Ok(TextWrite::Osc52(frame)) = engine.write_text("x", now, Duration::from_secs(1))
            else {
                panic!("expected the write-only fallback");
            };
            assert_eq!(frame, b"\x1b]52;c;eA==\x07");
        }

        let now = Instant::now();
        let mut engine = ClipboardEngine::new();
        engine.query_mode(now, Duration::from_secs(1)).unwrap();
        assert_eq!(
            engine.on_reply(b"\x1b[?5522;9$y", now),
            Some(ClipboardMode::Unknown)
        );

        let mut engine = ClipboardEngine::new();
        engine.query_mode(now, Duration::from_secs(1)).unwrap();
        assert!(engine.expire(now + Duration::from_secs(1)).is_empty());
        assert_eq!(engine.mode(), ClipboardMode::TimedOut);
    }

    #[test]
    fn missing_mode_reply_allows_only_bounded_single_frame_text_writes() {
        let now = Instant::now();
        let mut engine = ClipboardEngine::new();
        let write = |engine: &mut ClipboardEngine, text| {
            engine.write_text(text, now, Duration::from_secs(1))
        };
        engine.query_mode(now, MODE_QUERY_WAIT).unwrap();
        let too_large = "é".repeat(MAX_WRITE_TEXT_BYTES / 2 + 1);
        assert_eq!(
            write(&mut engine, &too_large).err(),
            Some(ClipboardError::TooLarge)
        );
        assert!(matches!(
            write(&mut engine, "early"),
            Ok(TextWrite::AwaitMode)
        ));
        assert_eq!(
            engine.on_reply(b"\x1b[?5522;2$y", now + MODE_QUERY_WAIT),
            None
        );
        assert_eq!(engine.mode(), ClipboardMode::TimedOut);
        assert!(engine.set_paste_events(true).is_err());
        assert_eq!(
            write(&mut engine, &too_large).err(),
            Some(ClipboardError::TooLarge)
        );
        let at_limit = &too_large[..MAX_WRITE_TEXT_BYTES];
        for text in ["", "?", "😃\r\n界\x00\x07\x1b\\\x1b]52;c;?\x07", at_limit] {
            let Ok(TextWrite::Osc52(frame)) = write(&mut engine, text) else {
                panic!("expected one OSC 52 frame");
            };
            let data = frame
                .strip_prefix(b"\x1b]52;c;")
                .unwrap()
                .strip_suffix(b"\x07")
                .unwrap();
            assert_eq!(STANDARD.decode(data).unwrap(), text.as_bytes());
            assert!(engine.active.is_none());
        }
        engine.reset();
        assert_eq!(
            write(&mut engine, "late").err(),
            Some(ClipboardError::Unverified)
        );
    }

    #[test]
    fn all_set_or_reset_modes_prefer_tracked_writes_even_after_a_refusal() {
        let now = Instant::now();
        for status in [1, 2, 3] {
            let mut engine = ClipboardEngine::new();
            engine.query_mode(now, MODE_QUERY_WAIT).unwrap();
            engine
                .on_reply(format!("\x1b[?5522;{status}$y").as_bytes(), now)
                .unwrap();
            if status == 3 {
                assert!(engine.set_paste_events(true).is_err());
                let action = engine
                    .write_text("once", now, MODE_QUERY_WAIT)
                    .unwrap()
                    .tracked();
                assert!(
                    engine
                        .on_osc_body(b"5522;type=read:status=OK:pw=dGVzdA==", now)
                        .is_none()
                );
                let done = format!("5522;type=write:status=DONE:id={}", action.id);
                assert!(matches!(
                    engine.on_osc_body(done.as_bytes(), now),
                    Some(ClipboardEvent::Completed {
                        result: ClipboardResult::Copied,
                        ..
                    })
                ));
            }
            for reason in ["EPERM", "ENOSYS", "EIO"] {
                let action = engine
                    .write_text("only once", now, MODE_QUERY_WAIT)
                    .unwrap()
                    .tracked();
                let response = format!("5522;type=write:status={reason}:id={}", action.id);
                assert!(matches!(
                    engine.on_osc_body(response.as_bytes(), now),
                    Some(ClipboardEvent::Completed {
                        result: ClipboardResult::Failed(_),
                        ..
                    })
                ));
            }
        }
    }

    #[test]
    fn paste_offer_is_granted_only_after_complete_repeated_password_sequence() {
        let now = Instant::now();
        let mut engine = enabled_engine(now);
        let password = STANDARD.encode(b"paste-event-token");
        let ok = format!("5522;type=read:status=OK:pw={password}:loc=primary");
        assert!(engine.on_osc_body(ok.as_bytes(), now).is_none());
        let mime_list = STANDARD.encode(b"text/plain image/png image/jpeg\n");
        let data = format!("5522;type=read:status=DATA:mime=Lg==:pw={password};{mime_list}");
        assert!(engine.on_osc_body(data.as_bytes(), now).is_none());
        let done = format!("5522;type=read:status=DONE:pw={password}");
        let Some(ClipboardEvent::Paste(grant)) = engine.on_osc_body(done.as_bytes(), now) else {
            panic!("expected paste grant after DONE");
        };
        assert!(grant.offers(ClipboardMime::TextPlain));
        assert!(grant.offers(ClipboardMime::Png));
        assert!(grant.offers(ClipboardMime::Jpeg));
        assert_eq!(grant.location, ClipboardLocation::Primary);
    }

    #[test]
    fn malformed_offer_password_or_body_discards_partial_offer() {
        let now = Instant::now();
        let mut engine = enabled_engine(now);
        let password = STANDARD.encode(b"paste-event-token");
        let ok = format!("5522;type=read:status=OK:pw={password}");
        assert!(engine.on_osc_body(ok.as_bytes(), now).is_none());
        let malformed = "5522;type=read:status=DATA:mime=Lg==:pw=not-base64;YWJj";
        assert!(engine.on_osc_body(malformed.as_bytes(), now).is_none());
        let done = format!("5522;type=read:status=DONE:pw={password}");
        assert!(engine.on_osc_body(done.as_bytes(), now).is_none());

        let ok = format!("5522;type=read:status=OK:pw={password}");
        assert!(engine.on_osc_body(ok.as_bytes(), now).is_none());
        let oversized = [
            b"5522;".as_slice(),
            vec![b'x'; MAX_OSC_BODY_BYTES].as_slice(),
        ]
        .concat();
        assert!(engine.on_osc_body(&oversized, now).is_none());
        let data = format!(
            "5522;type=read:status=DATA:mime=Lg==:pw={password};{}",
            STANDARD.encode(b"text/plain")
        );
        assert!(engine.on_osc_body(data.as_bytes(), now).is_none());
        assert!(engine.on_osc_body(done.as_bytes(), now).is_none());
    }

    #[test]
    fn draft_discard_invalidates_partial_and_completed_grants_without_mode_writes() {
        let now = Instant::now();
        let mut engine = enabled_engine(now);
        let password = STANDARD.encode(b"paste-event-token");
        let ok = format!("5522;type=read:status=OK:pw={password}");
        assert!(engine.on_osc_body(ok.as_bytes(), now).is_none());
        engine.discard_offer();
        let data = format!(
            "5522;type=read:status=DATA:mime=Lg==:pw={password};{}",
            STANDARD.encode(b"text/plain")
        );
        assert!(engine.on_osc_body(data.as_bytes(), now).is_none());

        let grant = offer(&mut engine, now, None);
        engine.discard_offer();
        assert_eq!(
            engine
                .read(grant, ClipboardMime::TextPlain, now, Duration::from_secs(1))
                .err(),
            Some(ClipboardError::StaleGrant)
        );
        assert_eq!(engine.mode(), ClipboardMode::SupportedEnabled);
    }

    #[test]
    fn read_uses_one_offered_mime_name_password_and_primary_location() {
        let now = Instant::now();
        let mut engine = enabled_engine(now);
        let preceding_write = engine
            .write_text("copy", now, Duration::from_secs(1))
            .unwrap()
            .tracked();
        let write_ack = format!("5522;type=write:status=DONE:id={}", preceding_write.id);
        assert!(matches!(
            engine.on_osc_body(write_ack.as_bytes(), now),
            Some(ClipboardEvent::Completed {
                result: ClipboardResult::Copied,
                ..
            })
        ));
        let grant = offer(&mut engine, now, Some("primary"));
        assert!(grant.offers(ClipboardMime::Jpeg));
        let action = engine
            .read(grant, ClipboardMime::TextPlain, now, Duration::from_secs(1))
            .unwrap();
        assert_ne!(preceding_write.id, action.id);
        let request = String::from_utf8_lossy(&action.bytes);
        assert!(request.contains("type=read:loc=primary:pw="));
        assert!(request.contains(":name=UGFzdGUgZXZlbnQ=:id="));
        assert!(request.ends_with(";dGV4dC9wbGFpbg==\x1b\\"));

        let Some(ClipboardEvent::Completed { id, result }) = finish_read(
            &mut engine,
            &action,
            ClipboardMime::TextPlain,
            b"hello",
            now,
        ) else {
            panic!("expected text completion");
        };
        assert_eq!(id, action.id);
        match result {
            ClipboardResult::Read(ClipboardData::Text(text)) => assert_eq!(text, "hello"),
            _ => panic!("expected typed text read"),
        }
    }

    #[test]
    fn read_data_chunks_are_reassembled_in_order() {
        let now = Instant::now();
        let mut engine = enabled_engine(now);
        let grant = offer(&mut engine, now, None);
        let action = engine
            .read(grant, ClipboardMime::TextPlain, now, Duration::from_secs(1))
            .unwrap();
        let text = "z".repeat(DATA_CHUNK_BYTES + 17);
        let Some(ClipboardEvent::Completed {
            result: ClipboardResult::Read(ClipboardData::Text(read)),
            ..
        }) = finish_read(
            &mut engine,
            &action,
            ClipboardMime::TextPlain,
            text.as_bytes(),
            now,
        )
        else {
            panic!("expected reassembled text");
        };
        assert_eq!(read, text);
    }

    #[test]
    fn image_reads_return_typed_png_and_jpeg_bytes() {
        for (mime, expected) in [
            (ClipboardMime::Png, b"\x89PNG\r\n\x1a\nraw".as_slice()),
            (ClipboardMime::Jpeg, b"\xff\xd8\xffraw".as_slice()),
        ] {
            let now = Instant::now();
            let mut engine = enabled_engine(now);
            let grant = offer(&mut engine, now, None);
            let action = engine
                .read(grant, mime, now, Duration::from_secs(1))
                .unwrap();
            let event = finish_read(&mut engine, &action, mime, expected, now).unwrap();
            match (mime, event) {
                (
                    ClipboardMime::Png,
                    ClipboardEvent::Completed {
                        result: ClipboardResult::Read(ClipboardData::Png(bytes)),
                        ..
                    },
                ) => assert_eq!(bytes, expected),
                (
                    ClipboardMime::Jpeg,
                    ClipboardEvent::Completed {
                        result: ClipboardResult::Read(ClipboardData::Jpeg(bytes)),
                        ..
                    },
                ) => assert_eq!(bytes, expected),
                _ => panic!("expected typed image bytes"),
            }
        }
    }

    #[test]
    fn read_rejects_unoffered_mime_and_bad_utf8() {
        let now = Instant::now();
        let mut engine = enabled_engine(now);
        let grant = offer_mimes(&mut engine, now, None, b"text/plain\n");
        assert_eq!(
            engine
                .read(grant, ClipboardMime::Png, now, Duration::from_secs(1))
                .err(),
            Some(ClipboardError::UnsupportedMime)
        );

        let grant = offer(&mut engine, now, None);
        assert_eq!(
            engine
                .read(grant, ClipboardMime::TextPlain, now, Duration::ZERO)
                .err(),
            Some(ClipboardError::InvalidTimeout)
        );

        let grant = offer(&mut engine, now, None);
        let action = engine
            .read(grant, ClipboardMime::TextPlain, now, Duration::from_secs(1))
            .unwrap();
        let ok = format!("5522;type=read:status=OK:id={}", action.id);
        assert!(engine.on_osc_body(ok.as_bytes(), now).is_none());
        let data = format!(
            "5522;type=read:status=DATA:mime={}:id={};{}",
            STANDARD.encode("text/plain"),
            action.id,
            STANDARD.encode([0xff])
        );
        assert!(engine.on_osc_body(data.as_bytes(), now).is_none());
        let done = format!("5522;type=read:status=DONE:id={}", action.id);
        assert!(matches!(
            engine.on_osc_body(done.as_bytes(), now),
            Some(ClipboardEvent::Completed {
                result: ClipboardResult::Failed(ClipboardError::InvalidUtf8),
                ..
            })
        ));
    }

    #[test]
    fn write_uses_fresh_ids_and_unpadded_concatenated_mime_chunks() {
        let now = Instant::now();
        let mut engine = test_engine(now);
        let text = "a".repeat(DATA_CHUNK_BYTES + 1);
        let first = engine
            .write_text(&text, now, Duration::from_secs(1))
            .unwrap()
            .tracked();
        assert!(first.bytes.starts_with(b"\x1b]5522;type=write:id="));
        assert!(first.bytes.ends_with(b"\x1b]5522;type=wdata\x1b\\"));
        let payloads = write_payloads(&first.bytes);
        assert_eq!(
            payloads
                .iter()
                .map(|payload| STANDARD.decode(payload).unwrap().len())
                .collect::<Vec<_>>(),
            vec![WRITE_DATA_CHUNK_BYTES, 2]
        );
        assert!(!payloads[0].contains(&b'='));
        assert_eq!(STANDARD.decode(payloads.concat()).unwrap(), text.as_bytes());
        let ack = format!("5522;type=write:status=DONE:id={}", first.id);
        assert!(matches!(
            engine.on_osc_body(ack.as_bytes(), now),
            Some(ClipboardEvent::Completed {
                result: ClipboardResult::Copied,
                ..
            })
        ));

        let second = engine
            .write_text("again", now, Duration::from_secs(1))
            .unwrap()
            .tracked();
        assert_ne!(first.id, second.id);
    }

    #[test]
    fn empty_write_has_a_mime_packet_then_a_bare_terminator() {
        let now = Instant::now();
        let mut engine = test_engine(now);
        let action = engine
            .write_text("", now, Duration::from_secs(1))
            .unwrap()
            .tracked();
        assert!(
            action
                .bytes
                .windows(b"type=wdata:mime=dGV4dC9wbGFpbg==;\x1b\\".len())
                .any(|window| { window == b"type=wdata:mime=dGV4dC9wbGFpbg==;\x1b\\" })
        );
        assert!(action.bytes.ends_with(b"\x1b]5522;type=wdata\x1b\\"));
        let payloads = write_payloads(&action.bytes);
        assert_eq!(payloads, vec![Vec::<u8>::new()]);
        assert_eq!(STANDARD.decode(payloads.concat()).unwrap(), b"");
    }

    #[test]
    fn only_one_transaction_is_active_and_cancelled_ids_cannot_complete_later() {
        let now = Instant::now();
        let mut engine = test_engine(now);
        let first = engine
            .write_text("first", now, Duration::from_secs(5))
            .unwrap()
            .tracked();
        assert_eq!(
            engine
                .write_text("second", now, Duration::from_secs(5))
                .err(),
            Some(ClipboardError::Busy)
        );
        assert!(matches!(
            engine.cancel(&first.id),
            Some(ClipboardEvent::Completed {
                result: ClipboardResult::Failed(ClipboardError::Cancelled),
                ..
            })
        ));
        let second = engine
            .write_text("second", now, Duration::from_secs(5))
            .unwrap()
            .tracked();
        assert_ne!(first.id, second.id);
        let late = format!("5522;type=write:status=DONE:id={}", first.id);
        assert!(engine.on_osc_body(late.as_bytes(), now).is_none());
        assert_eq!(
            engine.active.as_ref().map(|active| &active.id),
            Some(&second.id)
        );
    }

    #[test]
    fn denied_read_is_not_success_and_unmatched_ids_are_ignored() {
        let now = Instant::now();
        let mut engine = enabled_engine(now);
        let grant = offer(&mut engine, now, None);
        let action = engine
            .read(grant, ClipboardMime::TextPlain, now, Duration::from_secs(1))
            .unwrap();
        let wrong = "5522;type=read:status=EPERM:id=not-this-action";
        assert!(engine.on_osc_body(wrong.as_bytes(), now).is_none());
        assert_eq!(
            engine.active.as_ref().map(|active| &active.id),
            Some(&action.id)
        );
        let denied = format!("5522;type=read:status=EPERM:id={}", action.id);
        assert!(matches!(
            engine.on_osc_body(denied.as_bytes(), now),
            Some(ClipboardEvent::Completed {
                result: ClipboardResult::Failed(ClipboardError::Denied),
                ..
            })
        ));
    }

    #[test]
    fn malformed_or_oversized_osc_invalidates_active_read_and_late_done() {
        let now = Instant::now();
        let mut engine = enabled_engine(now);
        let grant = offer(&mut engine, now, None);
        let action = engine
            .read(grant, ClipboardMime::TextPlain, now, Duration::from_secs(5))
            .unwrap();
        let ok = format!("5522;type=read:status=OK:id={}", action.id);
        assert!(engine.on_osc_body(ok.as_bytes(), now).is_none());
        let data = format!(
            "5522;type=read:status=DATA:mime={}:id={};{}",
            STANDARD.encode("text/plain"),
            action.id,
            STANDARD.encode(b"prefix")
        );
        assert!(engine.on_osc_body(data.as_bytes(), now).is_none());
        assert!(matches!(
            engine.on_osc_body(b"5522;", now),
            Some(ClipboardEvent::Completed {
                result: ClipboardResult::Failed(ClipboardError::InvalidData),
                ..
            })
        ));
        let done = format!("5522;type=read:status=DONE:id={}", action.id);
        assert!(engine.on_osc_body(done.as_bytes(), now).is_none());

        let grant = offer(&mut engine, now, None);
        let action = engine
            .read(grant, ClipboardMime::TextPlain, now, Duration::from_secs(5))
            .unwrap();
        let oversized = [
            b"5522;".as_slice(),
            vec![b'x'; MAX_OSC_BODY_BYTES].as_slice(),
        ]
        .concat();
        assert!(matches!(
            engine.on_osc_body(&oversized, now),
            Some(ClipboardEvent::Completed {
                result: ClipboardResult::Failed(ClipboardError::InvalidData),
                ..
            })
        ));
        let done = format!("5522;type=read:status=DONE:id={}", action.id);
        assert!(engine.on_osc_body(done.as_bytes(), now).is_none());
    }

    #[test]
    fn first_response_after_deadline_is_timed_out_not_accepted() {
        let now = Instant::now();
        let mut engine = test_engine(now);
        let action = engine
            .write_text("once", now, Duration::from_secs(1))
            .unwrap()
            .tracked();
        let done = format!("5522;type=write:status=DONE:id={}", action.id);
        assert!(matches!(
            engine.on_osc_body(done.as_bytes(), now + Duration::from_secs(2)),
            Some(ClipboardEvent::Completed {
                result: ClipboardResult::Failed(ClipboardError::TimedOut),
                ..
            })
        ));
    }

    #[test]
    fn reset_cancels_action_and_disables_all_local_mode_state() {
        let now = Instant::now();
        let mut engine = test_engine(now);
        assert_eq!(engine.set_paste_events(false).unwrap(), MODE_DISABLE);
        let action = engine
            .write_text("copy", now, Duration::from_secs(2))
            .unwrap()
            .tracked();
        assert!(matches!(
            engine.reset().as_slice(),
            [ClipboardEvent::Completed {
                id,
                result: ClipboardResult::Failed(ClipboardError::Cancelled),
            }] if id == &action.id
        ));
        assert_eq!(engine.mode(), ClipboardMode::Unverified);
        assert_eq!(
            engine
                .write_text("later", now, Duration::from_secs(1))
                .err(),
            Some(ClipboardError::Unverified)
        );
    }

    #[test]
    fn clipboard_error_display_is_safe_and_specific() {
        assert_eq!(
            ClipboardError::Denied.to_string(),
            "clipboard access was denied"
        );
        assert_eq!(
            ClipboardError::TimedOut.to_string(),
            "clipboard operation timed out"
        );
    }
}
