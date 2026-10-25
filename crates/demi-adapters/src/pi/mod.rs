//! Pi RPC adapter (`pi --mode rpc`). Facts: REFERENCE › Pi RPC; S3.

mod codec;
mod harness;
mod hydrate;
pub use hydrate::{hydrate_messages, session_has_messages};

pub use codec::{ANSWER, Decoded, EncodeError, PiCodec, PiResponse};
pub use harness::{PiDriver, PiHarness};
