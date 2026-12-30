//! External contracts run with independent Worlds under the native test harness.
//! Compile process and terminal mechanics once. Scenario modules own their setup.
#[path = "../common/mod.rs"]
mod common;
#[path = "../common/pty.rs"]
mod pty;

mod artifacts;
mod artifacts_journey;
mod artifacts_subtree;
mod attach;
#[path = "../boards/mod.rs"]
mod boards;
mod bridge;
mod cli;
mod cli_attach;
mod cli_typed;
mod client_timeouts;
mod codemode;
mod compaction;
mod conversations;
mod daemon;
mod desk_authority;
mod fresh;
mod history;
mod hydration;
mod image_read;
mod input_parity;
mod jj;
mod lightweight;
mod panels;
mod project_conversations;
mod reboot_recovery;
mod terminal_doctor;
mod terminal_imports;
mod test_support;
mod transcript_links;
mod transcript_selection;
mod tui;
mod workspace_api;
mod workspace_free;
