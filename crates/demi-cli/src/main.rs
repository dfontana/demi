use std::{path::Path, sync::Arc, time::Duration};

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use demi_core::{AgentState, Command, Runtime, RuntimeConfig, ScriptedProvider, Snapshot, Store};
use tokio::time::{sleep, timeout};
use uuid::Uuid;

mod tui;

#[derive(Debug, Parser)]
#[command(
    name = "demi",
    version,
    about = "Local-first durable agent kernel demo"
)]
struct Cli {
    /// SQLite database path.
    #[arg(long, global = true, default_value = ".demi/context.sqlite")]
    db: std::path::PathBuf,
    #[command(subcommand)]
    command: CliCommand,
}

#[derive(Debug, Subcommand)]
enum CliCommand {
    /// Run a scripted child-agent and mailbox scenario (no real model provider).
    Demo,
    /// Open the interactive Ratatui frontend with the scripted provider (no real model).
    Tui,
    /// List known agents.
    Agents,
    /// Print one agent's transcript and pending mailbox.
    Transcript { agent_id: String },
    /// Search messages in a root agent's tree.
    Search { root_id: String, query: String },
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    prepare_database_parent(&cli.db)?;
    let store = Store::open(&cli.db)
        .await
        .with_context(|| format!("opening database {}", cli.db.display()))?;

    match cli.command {
        CliCommand::Demo => run_demo(store).await,
        CliCommand::Tui => tui::run(store).await,
        CliCommand::Agents => print_agents(&store).await,
        CliCommand::Transcript { agent_id } => print_transcript(&store, &agent_id).await,
        CliCommand::Search { root_id, query } => print_search(&store, &root_id, &query).await,
    }
}

fn prepare_database_parent(path: &Path) -> Result<()> {
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating database directory {}", parent.display()))?;
    }
    Ok(())
}

fn command_id() -> String {
    Uuid::new_v4().to_string()
}

async fn print_agents(store: &Store) -> Result<()> {
    let agents = store.agents().await?;
    if agents.is_empty() {
        println!("No agents.");
        return Ok(());
    }
    for agent in agents {
        println!(
            "{}\t{}\t{}\troot={}\tparent={}",
            agent.id,
            agent.name,
            state_label(agent.state),
            agent.root_id,
            agent.parent_id.as_deref().unwrap_or("-")
        );
    }
    Ok(())
}

async fn print_transcript(store: &Store, agent_id: &str) -> Result<()> {
    let snapshot = store
        .snapshot(agent_id)
        .await
        .with_context(|| format!("loading agent {agent_id}"))?;
    print_snapshot(&snapshot);
    Ok(())
}

fn print_snapshot(snapshot: &Snapshot) {
    println!(
        "agent={} name={:?} state={} root={} parent={}",
        snapshot.agent.id,
        snapshot.agent.name,
        state_label(snapshot.agent.state),
        snapshot.agent.root_id,
        snapshot.agent.parent_id.as_deref().unwrap_or("-")
    );
    println!("transcript:");
    if snapshot.messages.is_empty() {
        println!("  (empty)");
    } else {
        for message in &snapshot.messages {
            println!("  [{} #{}] {}", message.role, message.id, message.content);
        }
    }
    println!("pending mailbox:");
    if snapshot.mailbox.is_empty() {
        println!("  (empty)");
    } else {
        for mail in &snapshot.mailbox {
            println!(
                "  #{} kind={} source={} {}",
                mail.id,
                mail.kind,
                mail.source_id.as_deref().unwrap_or("user"),
                mail.content
            );
        }
    }
}

async fn print_search(store: &Store, root_id: &str, query: &str) -> Result<()> {
    let hits = store.search(root_id, query, 50).await?;
    if hits.is_empty() {
        println!("No matches under root {root_id:?} for {query:?}.");
        return Ok(());
    }
    for hit in hits {
        println!(
            "message_id={} agent_id={} {}",
            hit.message_id, hit.agent_id, hit.content
        );
    }
    Ok(())
}

async fn run_demo(store: Store) -> Result<()> {
    let runtime = Runtime::start(
        store.clone(),
        Arc::new(ScriptedProvider::new(Duration::from_millis(100))),
        RuntimeConfig::default(),
    )
    .await
    .context("starting scripted runtime")?;

    let scenario = demo_scenario(&store).await;
    let shutdown = runtime
        .shutdown()
        .await
        .context("shutting down scripted runtime");
    match (scenario, shutdown) {
        (Ok(()), Ok(())) => Ok(()),
        (Err(scenario), Ok(())) => Err(scenario),
        (Ok(()), Err(shutdown)) => Err(shutdown),
        (Err(scenario), Err(shutdown)) => {
            Err(scenario.context(format!("runtime shutdown also failed: {shutdown:#}")))
        }
    }
}

async fn demo_scenario(store: &Store) -> Result<()> {
    // Runtime::start performs conservative recovery before this inspection. It never
    // automatically retries a provider call that may have completed or incurred cost.
    let needs_attention = store
        .agents()
        .await?
        .iter()
        .filter(|agent| agent.state == AgentState::NeedsAttention)
        .count();

    let root = store
        .execute(
            &command_id(),
            Command::CreateRoot {
                name: "demo-root".to_owned(),
            },
        )
        .await?;
    let child = store
        .execute(
            &command_id(),
            Command::Spawn {
                parent_id: root.agent_id.clone(),
                name: "demo-child".to_owned(),
                prompt: "Report the durable milestone ID.".to_owned(),
            },
        )
        .await?;

    let (child_snapshot, root_snapshot) = timeout(Duration::from_secs(15), async {
        loop {
            let child_snapshot = store.snapshot(&child.agent_id).await?;
            let root_snapshot = store.snapshot(&root.agent_id).await?;
            let has_reply = child_snapshot
                .messages
                .iter()
                .any(|message| message.role == "assistant");
            let has_parent_mail = !root_snapshot.mailbox.is_empty();
            if has_reply && has_parent_mail {
                return Ok::<_, anyhow::Error>((child_snapshot, root_snapshot));
            }
            sleep(Duration::from_millis(30)).await;
        }
    })
    .await
    .context("timed out waiting for scripted child completion and parent mailbox")??;

    let hits = store.search(&root.agent_id, "milestone", 20).await?;
    println!("root_id={}", root.agent_id);
    println!("child_id={}", child.agent_id);
    println!("child_state={}", state_label(child_snapshot.agent.state));
    println!(
        "parent_mailbox_ids={}",
        root_snapshot
            .mailbox
            .iter()
            .map(|mail| mail.id.to_string())
            .collect::<Vec<_>>()
            .join(",")
    );
    println!("search_query=milestone");
    for hit in hits {
        println!(
            "search_hit message_id={} agent_id={} {}",
            hit.message_id, hit.agent_id, hit.content
        );
    }
    println!(
        "recovery: startup recovery ran; {needs_attention} agent(s) need explicit retry. Interrupted provider work is never retried automatically."
    );
    Ok(())
}

fn state_label(state: AgentState) -> &'static str {
    match state {
        AgentState::Idle => "idle",
        AgentState::Ready => "ready",
        AgentState::Running => "running",
        AgentState::WaitingInput => "waiting_input",
        AgentState::Cancelled => "cancelled",
        AgentState::NeedsAttention => "needs_attention",
    }
}

#[cfg(test)]
mod tests {
    use super::state_label;
    use demi_core::AgentState;

    #[test]
    fn state_labels_match_contract_wire_names() {
        assert_eq!(state_label(AgentState::WaitingInput), "waiting_input");
        assert_eq!(state_label(AgentState::NeedsAttention), "needs_attention");
    }
}
