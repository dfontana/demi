//! Demi's frontend-independent durable agent kernel.
//! No terminal, provider SDK, or extension runtime types cross this boundary.

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
compile_error!("Only Linux and macOS are supported.");

pub mod client;
pub mod context;
pub mod conversation;
pub mod managed_workspace;
pub mod model;
pub mod native;
pub mod native_policy;
pub mod process;
pub use process::{
    ApprovedProcessHost, ProcessArguments, ProcessObservation, ProcessStop, ProcessStream,
    ProcessTermination,
};
pub mod provider;
pub mod recovery;
pub use provider::*;
pub mod runtime;
pub mod store;
pub mod tasks;

pub use model::*;
pub use runtime::{
    ApprovalProposalAdvertisement, ApprovalProposalHost, ApprovedWriteHost, Provider, Runtime,
    RuntimeConfig, ScriptedProvider, TurnOutcome, TurnResult, WriteProposalAdvertisement,
    WriteProposalHost,
};
pub use store::{
    ApprovalDecision, ApprovalProposal, ApprovalRequest, ApprovedDispatch, EffectGrant, EffectKind,
    ParkedApproval, ParkedDispatch, PendingApproval, RootPolicy, RunAuthority, Store,
    WriteProposal,
};
