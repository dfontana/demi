//! Pi RPC adapter (`pi --mode rpc`). Facts: REFERENCE › Pi RPC; S3.

mod codec;

pub use codec::{ANSWER, Decoded, EncodeError, PiCodec, PiResponse};
