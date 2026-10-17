//! Offline owner pair closure only. Core fences are the sole authority; do not recover,
//! inspect a typed request, reconstruct a registration, or start any runtime here.
use std::io::{self, Write};

use anyhow::Result;
use demi_core::Store;

/// Recognize the first known subcommand, not its name used as legacy data or DB path.
/// Unknown prefixes must not expose arguments through clap's diagnostic renderer.
/// The only value-taking top-level option is --db; clap still owns all validation.
pub fn requested() -> bool {
    let cli = <super::Cli as clap::CommandFactory>::command();
    let mut args = std::env::args_os().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--db" {
            args.next();
        } else if let Some(command) = cli
            .get_subcommands()
            .find(|command| arg == command.get_name())
        {
            return command.get_name() == "close-approval-call";
        }
    }
    false
}

pub async fn run(store: &Store, id: &str, evidence: &str) -> Result<()> {
    // Pass bytes unchanged, including evidence whitespace, to existing core validation
    // and exact-repeat semantics. Never render the private returned approval record.
    store
        .close_interrupted_approval(id, evidence)
        .await
        .map_err(|_| anyhow::anyhow!("approval call closure unavailable"))?;
    tokio::task::spawn_blocking(|| -> io::Result<()> {
        let mut stdout = io::stdout().lock();
        stdout.write_all(
            b"Interrupted approval call closed; no effect reconciled or agent retried.\n",
        )?;
        stdout.flush()
    })
    .await
    .map_err(|_| output_unavailable())?
    .map_err(|_| output_unavailable())
}

fn output_unavailable() -> anyhow::Error {
    // The pair is already committed. Output failure is not permission to replay.
    anyhow::anyhow!(
        "approval call closure output unavailable; inspect persisted closure before retrying"
    )
}
