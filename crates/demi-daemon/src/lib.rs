//! `demid`: the per-user daemon (DESIGN §4, §5). It supervises harness
//! children through per-agent shims, keeps the registry, and serves the
//! JSON-RPC API on `<runtime>/demid.sock`.

mod admission;
mod agent;
mod attach;
mod cache;
pub mod config;
mod daemon;
mod delivery;
mod history;
mod mcp;
mod notifications;
pub mod paths;
mod pi_agent_dir;
mod push;
pub mod registry;
mod server;
mod shim;
pub mod util;
pub mod workspace;

pub use daemon::{Config, PendingDeliveryGuard, RESUME_MESSAGE, RegistryPendingDeliveries, run};
