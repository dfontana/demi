//! Provider-free, explicit local owner context operations. Close TUI first.
use anyhow::{Result, ensure};
use clap::Subcommand;
use demi_core::{
    Store,
    context::{CompactionSource, MAX_SOURCE_BYTES, MAX_SUMMARY_BYTES, SummaryMetadata},
};
use std::{
    io::{Read, Write},
    path::PathBuf,
};

#[derive(Debug, Subcommand)]
pub enum ContextCommand {
    /// Export a bounded immutable transcript prefix and its source hash as JSON.
    Source { agent_id: String, through: i64 },
    /// Persist AND select caller-written summary text. No model/provider is called.
    /// SOURCE is saved JSON from `context source`; SUMMARY is a UTF-8 text file.
    Compact {
        command_id: String,
        #[arg(long)]
        source: PathBuf,
        #[arg(long)]
        summary: PathBuf,
        #[arg(long)]
        provenance: String,
        #[arg(long, required = true)]
        confirm: bool,
    },
    /// Inspect current agent state/generation before a fenced selection change.
    State { agent_id: String },
    /// Inspect the selected immutable summary, if any (including stale versions).
    Selected { agent_id: String },
    /// Explicitly select an existing version; omit --summary to clear selection.
    Select {
        command_id: String,
        agent_id: String,
        generation: i64,
        #[arg(long)]
        summary: Option<String>,
        #[arg(long, required = true)]
        confirm: bool,
    },
    /// Exclude original messages through ID from SEARCH ONLY; 0 restores all.
    /// Does not erase originals or change provider context/summary selection.
    RetainSearch {
        command_id: String,
        agent_id: String,
        generation: i64,
        through: i64,
        #[arg(long, required = true)]
        confirm: bool,
    },
    /// Deterministically rebuild the eligible transcript index, not prompt context.
    RebuildSearch {
        #[arg(long, required = true)]
        confirm: bool,
    },
}

fn read_bounded(path: &PathBuf, max: usize) -> Result<String> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(max as u64 + 1)
        .read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= max, "context input exceeds bound");
    Ok(String::from_utf8(bytes)?)
}
fn print(value: impl serde::Serialize) -> Result<()> {
    let mut out = std::io::stdout().lock();
    serde_json::to_writer(&mut out, &value)?;
    writeln!(out)?;
    out.flush()?;
    Ok(())
}
pub async fn run(store: &Store, command: ContextCommand) -> Result<()> {
    inner(store, command).await.map_err(|_| {
        anyhow::anyhow!("context operation failed; inspect saved state before resubmitting")
    })
}
async fn inner(store: &Store, command: ContextCommand) -> Result<()> {
    match command {
        ContextCommand::Source { agent_id, through } => {
            print(store.compaction_source(&agent_id, through).await?)
        }
        ContextCommand::Compact {
            command_id,
            source,
            summary,
            provenance,
            confirm: _,
        } => {
            let source: CompactionSource =
                serde_json::from_str(&read_bounded(&source, MAX_SOURCE_BYTES * 2)?)?;
            let text = read_bounded(&summary, MAX_SUMMARY_BYTES)?;
            print(
                store
                    .compact_context(
                        &command_id,
                        source.basis,
                        text,
                        SummaryMetadata {
                            provenance,
                            model: None,
                            usage: None,
                        },
                    )
                    .await?,
            )
        }
        ContextCommand::State { agent_id } => print(store.snapshot(&agent_id).await?.agent),
        ContextCommand::Selected { agent_id } => {
            print(store.selected_context_summary(&agent_id).await?)
        }
        ContextCommand::Select {
            command_id,
            agent_id,
            generation,
            summary,
            confirm: _,
        } => print(
            store
                .select_context_summary(&command_id, &agent_id, generation, summary.as_deref())
                .await?,
        ),
        ContextCommand::RetainSearch {
            command_id,
            agent_id,
            generation,
            through,
            confirm: _,
        } => print(
            store
                .set_search_retention(&command_id, &agent_id, generation, through)
                .await?,
        ),
        ContextCommand::RebuildSearch { confirm: _ } => {
            store.rebuild_search().await?;
            print(serde_json::json!({"search_rebuilt":true}))
        }
    }
}
