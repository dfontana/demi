#![recursion_limit = "256"]

//! Demi's wire vocabulary.
//!
//! Transcript items, live updates, permission requests and question forms are
//! ACP schema types ([`acp`]). Fields ACP lacks travel in ACP `_meta` under the
//! `demi` key ([`meta`]). Daemon state that ACP has no notion of (agent rows,
//! lifecycle, spawn specs, event cursors) is defined here.

/// ACP v1 schema types (`agent-client-protocol-schema`, pinned).
pub use agent_client_protocol_schema::v1 as acp;

pub mod agent;
pub mod artifact;
pub mod attach;
pub mod attachment;
pub mod authority;
pub mod board;
pub mod cache;
pub mod chat;
pub mod control;
pub mod conversation;
pub mod daemon;
pub mod delivery;
pub mod env;
pub mod envelope;
pub mod event;
pub mod forest;
pub mod history;
pub mod ids;
pub mod interaction;
pub mod mcp;
pub mod meta;
pub mod panel;
pub mod project;
#[cfg(feature = "codegen")]
pub mod schema;
pub mod topics;
pub mod transcript;
#[cfg(feature = "codegen")]
pub mod ts;
pub mod workspace;

/// Bumped on any incompatible change to the daemon API or these types.
pub const PROTOCOL_VERSION: u32 = 9;

/// For `skip_serializing_if` on scalar fields whose default is omitted.
pub(crate) fn is_default<T: Default + PartialEq>(value: &T) -> bool {
    *value == T::default()
}
