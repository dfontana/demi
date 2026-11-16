//! Pi RPC adapter (`pi --mode rpc`). Facts: REFERENCE › Pi RPC; S3.

mod bridge;
mod codec;
mod commands;
mod harness;
mod hydrate;
mod text;
mod wire;

/// How diagnostics name the shim's record cap (`demi_shim`'s `MAX_RECORD`,
/// 8 MiB; adapters may not depend on the shim, DESIGN §3).
const RECORD_CAP_LABEL: &str = "8 MiB";

pub use hydrate::{entry_tail, hydrate_entries};

pub use crate::tools::DEMI_BRIDGE_TOOL_NAMES;
pub use codec::{
    DEFAULT_RATE_LIMIT_PATTERNS, Decoded, EncodeError, MAX_IMAGE_BASE64, PiCodec, PiResponse,
};
pub use commands::{builtin_commands, validate_prompt};
pub use harness::{PiHarness, validate_thinking, validate_tools};
