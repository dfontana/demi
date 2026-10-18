//! Demi's frontend-independent durable agent kernel.
//! No terminal, provider SDK, or extension runtime types cross this boundary.

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
compile_error!("Only Linux and macOS are supported.");

pub mod client;
pub mod context;
pub mod model;
pub mod native;
pub mod provider;
pub use provider::*;
pub mod runtime;
pub mod store;

pub use model::*;
pub use runtime::{
    ApprovedWriteHost, Provider, Runtime, RuntimeConfig, ScriptedProvider, TurnOutcome, TurnResult,
    WriteProposalAdvertisement, WriteProposalHost,
};
pub use store::{
    ApprovalDecision, ApprovalRequest, ApprovedDispatch, EffectGrant, EffectKind, ParkedApproval,
    ParkedDispatch, PendingApproval, RootPolicy, RunAuthority, Store, WriteProposal,
};
