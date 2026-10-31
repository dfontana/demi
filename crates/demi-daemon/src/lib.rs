//! `demid`: the per-user daemon (DESIGN §4, §5). It supervises harness
//! children through per-agent shims, keeps the registry, and serves the
//! JSON-RPC API on `<runtime>/demid.sock`.

mod admission;
mod agent;
mod attach;
pub mod config;
mod daemon;
mod history;
pub mod paths;
pub mod profiles;
pub mod registry;
mod server;
mod shim;
pub mod util;
pub mod workspace;

pub use daemon::{Config, NoPendingDeliveries, PendingDeliveryGuard, RESUME_MESSAGE, run};
