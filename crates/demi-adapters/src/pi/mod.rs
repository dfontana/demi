//! Pi RPC adapter (`pi --mode rpc`). Facts: REFERENCE › Pi RPC; S3.

mod bridge;
mod codec;
mod harness;
mod hydrate;
pub use hydrate::{entry_tail, hydrate_entries};

pub use codec::{ANSWER, Decoded, EncodeError, PiCodec, PiResponse};
pub use harness::{PiDriver, PiHarness};
