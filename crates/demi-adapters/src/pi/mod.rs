//! Pi RPC adapter (`pi --mode rpc`). See `docs/architecture.md#pi-and-normalized-transcripts`.

mod bridge;
mod codec;
mod commands;
mod harness;
mod hydrate;
mod text;
mod wire;

/// How diagnostics name demid's 8 MiB framing cap.
const RECORD_CAP_LABEL: &str = "8 MiB";

pub use hydrate::{entry_tail, hydrate_entries};

pub use crate::tools::{DEMI_BRIDGE_TOOL_NAMES, DIRECTOR_BRIDGE_TOOL_NAMES, DIRECTOR_CREATE_TOOL};
pub use codec::{
    DEFAULT_RATE_LIMIT_PATTERNS, Decoded, EncodeError, MAX_IMAGE_BASE64, PiCodec, PiResponse,
};
pub use commands::{builtin_commands, validate_prompt};
pub use harness::{
    PiHarness, matches_headless_session, pi_command, validate_thinking, validate_tools,
};
