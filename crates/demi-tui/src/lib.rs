//! The terminal frontend. This crate knows only Demi protocol types, the
//! renderer and the editor; a host supplies daemon operations and external
//! actions. It never connects to a daemon or harness itself.

mod app;
#[cfg(any(test, feature = "integration-test-support"))]
mod clipboard;
mod editor;
mod files;
mod graphics;
mod literal;
mod operation_id;
mod terminal;
mod worker;

pub use app::{
    ActionJob, ActionOutput, AlertFeed, BoardRead, BoardReadResult, DeskRead, DeskReadResult,
    DeskWrite, DeskWriteResult, ForegroundAction, Host, HostAction, InputReporter, OpenAlertFeed,
    OperationError, OperationResult, PreparedAction, ReceiptTransport, ReviewNotes, Snapshot,
    Subscription, TreeOperation, TreeReceipt, resume_all_order, run,
};
pub use terminal::probe::{Capability, TerminalProbe, probe_terminal};
pub use terminal::with_terminal_suspended;

#[cfg(feature = "integration-test-support")]
#[doc(hidden)]
pub use app::test_support::{
    run_pty_child, use_file_clipboard, use_lazy_syntax, use_test_artifact_opener,
};
