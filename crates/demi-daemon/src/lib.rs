//! `demid`: the per-user daemon. It supervises harness
//! children with direct stdio and private writer guards, keeps the registry, and serves the
//! JSON-RPC API on `<runtime>/demid.sock`.

mod admission;
mod agent;
mod artifacts;
mod attach;
mod attachments;
mod authority;
mod board_rpc;
mod cache;
pub mod config;
mod daemon;
mod delivery;
pub mod guard;
mod history;
mod journal;
mod mcp;
mod notifications;
mod panel;
pub mod paths;
mod pi_agent_dir;
mod push;
mod record;
mod recovery;
mod registry;
mod reports;
mod server;
pub mod util;
pub mod workspace;
pub mod writer;

pub use daemon::{Config, run};
