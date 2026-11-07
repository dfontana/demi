//! Pi RPC adapter (`pi --mode rpc`). Facts: REFERENCE › Pi RPC; S3.

mod bridge;
mod codec;
mod commands;
mod harness;
mod hydrate;
pub use hydrate::{entry_tail, hydrate_entries};

pub use codec::{
    ANSWER, DEFAULT_RATE_LIMIT_PATTERNS, Decoded, EncodeError, MAX_IMAGE_BASE64, PiCodec,
    PiResponse,
};
pub use commands::{builtin_commands, validate_prompt};
pub use harness::{DEMI_BRIDGE_TOOL_NAMES, PiDriver, PiHarness};
