//! Pi RPC adapter (`pi --mode rpc`). Facts: REFERENCE › Pi RPC; S3.

mod codec;

pub use codec::{Decoded, EncodeError, PiCodec, PiResponse};
