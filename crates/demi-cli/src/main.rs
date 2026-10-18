use std::{path::Path, sync::Arc, time::Duration};

use anyhow::{Context, Result, ensure};
use clap::{Parser, Subcommand, ValueEnum};
use demi_core::{
    AgentState, Invocation, Provider, Resolution, Runtime, RuntimeConfig, ScriptedProvider,
    Snapshot, Store, client::ClientCommand as Command,
};
use tokio::time::{sleep, timeout};
use uuid::Uuid;

mod approval_closure;
mod approval_review;
mod context;
#[cfg(test)]
mod read_host_tests;
mod resources;
mod tui;
mod write_dispatch;
mod write_grants;
#[cfg(test)]
mod write_host_tests;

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
    Tui {
        /// Opt-in real provider; default is the deterministic fixture.
        #[arg(long, value_enum, default_value_t = CliProvider::Scripted)]
        provider: CliProvider,
        /// Required only for --provider openai. Public model identifier, not a credential.
        #[arg(long)]
        model: Option<String>,
        /// Explicit saved workspace scope for bounded read tools (agents still require grants).
        #[arg(long = "read-workspace")]
        read_workspace: Option<String>,
        /// Explicit saved scope for approval-only file-edit proposals; never approves or writes.
        /// Optional Read must use the identical scope. Agents still require separate Write grants.
        #[arg(long = "write-workspace")]
        write_workspace: Option<String>,
    },
    /// Save an inert workspace registration for separate grants; grants/enables nothing itself.
    RegisterWorkspace {
        root: std::path::PathBuf,
        /// Explicit ignored path prefix (repeatable); new registrations also apply .gitignore rules.
        #[arg(long = "ignore")]
        ignored: Vec<String>,
        #[arg(long, required = true)]
        confirm: bool,
    },
    /// Inspect stored workspace scope/root/policy descriptors as JSON (never file contents).
    ListWorkspaces,
    /// Inspect one agent's workspace grant as JSON (read-only; no filesystem access).
    WorkspaceGrant { agent_id: String },
    /// Grant a registered, revalidated scope to one existing agent (configuration only).
    GrantWorkspace {
        agent_id: String,
        scope: String,
        #[arg(long, required = true)]
        confirm: bool,
    },
    /// Revoke an agent's workspace grant; fence pending worker results by epoch.
    RevokeWorkspace {
        agent_id: String,
        #[arg(long, required = true)]
        confirm: bool,
    },
    /// Inspect one agent's separate Write grant as JSON; no filesystem access. Close TUI first.
    WriteWorkspaceGrant { agent_id: String },
    /// Configure a registered Write scope offline, not per-request approval or process permission.
    /// Close TUI first. Every grant (even the same scope) advances the epoch and fences approvals.
    GrantWriteWorkspace {
        agent_id: String,
        scope: String,
        #[arg(long, required = true)]
        confirm: bool,
    },
    /// Revoke only Write permission offline, even if the root is missing. Close TUI first.
    /// Every revoke advances the epoch; no effect is undone or dispatched.
    RevokeWriteWorkspace {
        agent_id: String,
        #[arg(long, required = true)]
        confirm: bool,
    },
    /// Check-only proposed Write configuration; no effect, grant, approval or runtime enabled.
    /// Close TUI first. This is not an authorization receipt or Write-enabled startup check.
    CheckWriteWorkspace {
        agent_id: String,
        write_scope: String,
        /// Proposed Read scope, if any; must be the exact same opaque ID as WRITE_SCOPE.
        #[arg(long = "read-workspace", value_name = "READ_SCOPE")]
        read_workspace: Option<String>,
    },
    /// Privately review and approve/deny one parked file edit; never execute or schedule it.
    ReviewFileEdit { approval_id: String },
    /// Submit one separately approved file edit offline. Close TUI first; no provider or recovery.
    /// Admission is not completion. Never automatically retry an unknown effect.
    DispatchFileEdit {
        approval_id: String,
        #[arg(long = "write-workspace", value_name = "SCOPE")]
        write_workspace: String,
        #[arg(long, required = true)]
        confirm: bool,
    },
    /// List known agents.
    Agents,
    /// Print one agent's transcript and pending mailbox.
    Transcript { agent_id: String },
    /// Search messages in a root agent's tree.
    Search {
        root_id: String,
        query: String,
        #[arg(long)]
        agent: Option<String>,
        #[arg(long, default_value_t = 0)]
        after: i64,
        #[arg(long)]
        through: Option<i64>,
        #[arg(long, default_value_t = 50)]
        limit: usize,
    },
    /// Explicit offline compaction/selection and search-only retention. No provider.
    Context {
        #[command(subcommand)]
        command: context::ContextCommand,
    },
    /// Discover or explicitly send one bounded native resource as untrusted owner input.
    Resources {
        #[command(subcommand)]
        command: resources::ResourcesCommand,
    },
    /// List invocation effects as JSON Lines (all states for an agent; unresolved only otherwise).
    Effects {
        /// Include all invocation states for this agent. Without it, list unresolved effects globally.
        #[arg(long)]
        agent: Option<String>,
        /// Return entries with sequence greater than this cursor.
        #[arg(long, default_value_t = 0)]
        after: i64,
        /// Maximum page size (1-100).
        #[arg(long, default_value_t = 50)]
        limit: usize,
    },
    /// Explicitly classify interrupted runs; never replays external effects.
    Recover,
    /// Close an interrupted native tool-result pair without replay or effect reconciliation.
    CloseNativeCall {
        invocation_id: String,
        /// Non-secret evidence for closing the missing result; run recover first.
        #[arg(long)]
        evidence: String,
        /// Acknowledge that closure does not prove an outcome or retry the agent.
        #[arg(long, required = true)]
        confirm: bool,
    },
    /// Close one durably fenced parked approval's missing result; no recovery or dispatch.
    /// Close TUI first. Local owner argv is trusted, not authenticated identity or presence.
    CloseApprovalCall {
        /// Exact approval/unsafe invocation ID, not the provider invocation or call ID.
        invocation_id: String,
        /// Non-secret closure evidence; this does not assert an effect outcome or make Retry safe.
        #[arg(long)]
        evidence: String,
        /// Acknowledge closure only: no reconciliation, grant/decision change, or agent retry.
        #[arg(long, required = true)]
        confirm: bool,
    },
    /// Reconcile an ambiguous effect using non-secret operator evidence.
    ResolveEffect {
        invocation_id: String,
        #[arg(value_enum)]
        resolution: CliResolution,
        /// Non-secret evidence supporting this operator assertion.
        #[arg(long)]
        evidence: String,
        /// Acknowledge that this is operator evidence, not rollback or external verification.
        #[arg(long, required = true)]
        confirm: bool,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum CliResolution {
    Succeeded,
    Failed,
    #[value(name = "not-started")]
    NotStarted,
}

impl From<CliResolution> for Resolution {
    fn from(value: CliResolution) -> Self {
        match value {
            CliResolution::Succeeded => Self::Succeeded,
            CliResolution::Failed => Self::Failed,
            CliResolution::NotStarted => Self::NotStarted,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum CliProvider {
    Scripted,
    Openai,
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::try_parse().unwrap_or_else(|error| {
        let approval_closure = approval_closure::requested("close-approval-call");
        let write_dispatch = approval_closure::requested("dispatch-file-edit");
        let tui = approval_closure::requested("tui");
        let context = approval_closure::requested("context");
        let resources = approval_closure::requested("resources");
        let search = approval_closure::requested("search");
        // clap can echo malformed untrusted arguments. This sensitive command's errors
        // must remain fixed ASCII too, including invalid UTF-8 and unexpected options.
        let review = std::env::args_os().any(|arg| arg == "review-file-edit");
        let write_check = std::env::args_os().any(|arg| arg == "check-write-workspace");
        let write_grant = std::env::args_os().any(|arg| {
            arg == "write-workspace-grant"
                || arg == "grant-write-workspace"
                || arg == "revoke-write-workspace"
        });
        if (approval_closure
            || write_dispatch
            || tui
            || context
            || resources
            || search
            || review
            || write_grant
            || write_check)
            && !matches!(
                error.kind(),
                clap::error::ErrorKind::DisplayHelp | clap::error::ErrorKind::DisplayVersion
            )
        {
            if write_dispatch {
                eprintln!("invalid dispatch-file-edit arguments; use dispatch-file-edit --help");
            } else if tui {
                eprintln!("invalid tui arguments; use tui --help");
            } else if approval_closure {
                eprintln!("invalid close-approval-call arguments; use close-approval-call --help");
            } else if context {
                eprintln!("invalid context arguments; use context --help");
            } else if resources {
                eprintln!("invalid resources arguments; use resources --help");
            } else if search {
                eprintln!("invalid search arguments; use search --help");
            } else if write_grant {
                eprintln!("invalid write workspace grant arguments; use --help");
            } else if review {
                eprintln!("invalid review-file-edit arguments; use review-file-edit --help");
            } else {
                eprintln!(
                    "invalid check-write-workspace arguments; use check-write-workspace --help"
                );
            }
            std::process::exit(2);
        }
        error.exit()
    });
    let write_grant = matches!(
        &cli.command,
        CliCommand::WriteWorkspaceGrant { .. }
            | CliCommand::GrantWriteWorkspace { .. }
            | CliCommand::RevokeWriteWorkspace { .. }
    );
    let write_check = matches!(&cli.command, CliCommand::CheckWriteWorkspace { .. });
    let approval_closure = matches!(&cli.command, CliCommand::CloseApprovalCall { .. });
    let write_dispatch = matches!(&cli.command, CliCommand::DispatchFileEdit { .. });
    let tui = matches!(&cli.command, CliCommand::Tui { .. });
    let context_or_search = matches!(
        &cli.command,
        CliCommand::Context { .. } | CliCommand::Search { .. }
    );
    let resources = matches!(&cli.command, CliCommand::Resources { .. });
    let result = run_command(cli).await;
    if write_grant
        || write_check
        || approval_closure
        || write_dispatch
        || tui
        || context_or_search
        || resources
    {
        // Only fixed, sanitized errors leave these command arms. Display (not anyhow's
        // Debug) also prevents optional environment-enabled backtraces from escaping.
        // run_command has already dropped its Store; committed mutations are not retried.
        if let Err(error) = result {
            eprintln!("Error: {error}");
            std::process::exit(1);
        }
        Ok(())
    } else {
        result
    }
}

async fn run_command(cli: Cli) -> Result<()> {
    if let CliCommand::Resources {
        command: resources::ResourcesCommand::List { sources },
    } = &cli.command
    {
        return resources::list(sources.clone()).await;
    }
    if let CliCommand::Effects { after, limit, .. } = &cli.command {
        validate_effect_page(*after, *limit)?;
    }
    let opening = async {
        prepare_database_parent(&cli.db)?;
        Store::open(&cli.db)
            .await
            .with_context(|| format!("opening database {}", cli.db.display()))
    }
    .await;
    let store = if matches!(
        &cli.command,
        CliCommand::WriteWorkspaceGrant { .. }
            | CliCommand::GrantWriteWorkspace { .. }
            | CliCommand::RevokeWriteWorkspace { .. }
    ) {
        opening.map_err(|_| anyhow::anyhow!("write workspace grant database unavailable"))?
    } else if matches!(&cli.command, CliCommand::CheckWriteWorkspace { .. }) {
        opening.map_err(|_| anyhow::anyhow!("write workspace check database unavailable"))?
    } else if matches!(&cli.command, CliCommand::CloseApprovalCall { .. }) {
        opening.map_err(|_| anyhow::anyhow!("approval call closure database unavailable"))?
    } else if matches!(&cli.command, CliCommand::DispatchFileEdit { .. }) {
        opening.map_err(|_| anyhow::anyhow!("file-edit dispatch database unavailable"))?
    } else if matches!(&cli.command, CliCommand::Tui { .. }) {
        opening.map_err(|_| anyhow::anyhow!("TUI database unavailable"))?
    } else if matches!(&cli.command, CliCommand::Context { .. }) {
        opening.map_err(|_| anyhow::anyhow!("context database unavailable"))?
    } else if matches!(&cli.command, CliCommand::Search { .. }) {
        opening.map_err(|_| anyhow::anyhow!("search database unavailable"))?
    } else if matches!(
        &cli.command,
        CliCommand::Resources {
            command: resources::ResourcesCommand::Apply { .. }
        }
    ) {
        opening.map_err(|_| anyhow::anyhow!("resource consumer database unavailable"))?
    } else if matches!(&cli.command, CliCommand::ReviewFileEdit { .. }) {
        opening.map_err(|_| anyhow::anyhow!("file-edit review database unavailable"))?
    } else {
        opening?
    };

    match cli.command {
        CliCommand::Demo => run_demo(store).await,
        CliCommand::Tui {
            provider,
            model,
            read_workspace,
            write_workspace,
        } => {
            // Validate and reconstruct before provider construction (including credential access),
            // recovery, scheduling, root creation, or terminal entry. No writer is installed.
            // The synchronous factory has only fixed safe CLI errors. Retain those
            // actionable messages without exposing arbitrary factory errors in the shared API.
            let mut provider_error = None;
            let preparation = demi_workspace::startup::prepare(
                &store,
                read_workspace.as_deref(),
                write_workspace.as_deref(),
                || -> Result<Arc<dyn Provider>> {
                    let result = (|| {
                        let chosen: Arc<dyn Provider> = match provider {
                            CliProvider::Scripted => {
                                ensure!(model.is_none(), "--model requires --provider openai");
                                Arc::new(ScriptedProvider::new(Duration::from_millis(250)))
                            }
                            CliProvider::Openai => {
                                let model = model.as_deref().ok_or_else(|| {
                                    anyhow::anyhow!("--provider openai requires --model MODEL")
                                })?;
                                Arc::new(demi_provider::OpenAiProvider::from_env(model)
                                    .map_err(|_| anyhow::anyhow!("OpenAI configuration unavailable: set OPENAI_API_KEY and a valid --model (no credential is printed)"))?)
                            }
                        };
                        Ok(chosen)
                    })();
                    if let Err(error) = &result {
                        provider_error = Some(error.to_string());
                    }
                    result
                },
            )
            .await;
            let prepared = match preparation {
                Ok(prepared) => prepared,
                Err(error) => {
                    if let Some(message) = provider_error {
                        return Err(anyhow::anyhow!(message));
                    }
                    return Err(error);
                }
            };
            tui::run(
                store,
                prepared.provider,
                prepared.read_host,
                prepared.write_proposal_host,
            )
            .await
            .map_err(|_| anyhow::anyhow!("TUI unavailable"))
        }
        CliCommand::RegisterWorkspace {
            root,
            ignored,
            confirm: _,
        } => {
            let registration =
                demi_workspace::registration::register(&store, &root, ignored).await?;
            println!("{}", serde_json::to_string(&registration)?);
            Ok(())
        }
        CliCommand::ListWorkspaces => {
            println!(
                "{}",
                serde_json::to_string(&store.registered_workspaces().await?)?
            );
            Ok(())
        }
        CliCommand::WorkspaceGrant { agent_id } => {
            println!(
                "{}",
                serde_json::to_string(&store.workspace_grant(&agent_id).await?)?
            );
            Ok(())
        }
        CliCommand::GrantWorkspace {
            agent_id,
            scope,
            confirm: _,
        } => {
            demi_workspace::registration::grant(&store, &agent_id, &scope).await?;
            println!("workspace grant configured for {agent_id}");
            Ok(())
        }
        CliCommand::RevokeWorkspace {
            agent_id,
            confirm: _,
        } => {
            store.revoke_registered_workspace(&agent_id).await?;
            println!("workspace grant revoked for {agent_id}");
            Ok(())
        }
        CliCommand::WriteWorkspaceGrant { agent_id } => {
            write_grants::inspect(&store, &agent_id).await
        }
        CliCommand::GrantWriteWorkspace {
            agent_id,
            scope,
            confirm: _,
        } => write_grants::grant(&store, &agent_id, &scope).await,
        CliCommand::RevokeWriteWorkspace {
            agent_id,
            confirm: _,
        } => write_grants::revoke(&store, &agent_id).await,
        CliCommand::CheckWriteWorkspace {
            agent_id,
            write_scope,
            read_workspace,
        } => write_grants::check(&store, &agent_id, &write_scope, read_workspace.as_deref()).await,
        CliCommand::ReviewFileEdit { approval_id } => {
            approval_review::run(&store, &approval_id).await
        }
        CliCommand::DispatchFileEdit {
            approval_id,
            write_workspace,
            confirm: _,
        } => write_dispatch::run(&store, &approval_id, &write_workspace).await,
        CliCommand::Agents => print_agents(&store).await,
        CliCommand::Transcript { agent_id } => print_transcript(&store, &agent_id).await,
        CliCommand::Search {
            root_id,
            query,
            agent,
            after,
            through,
            limit,
        } => print_search(
            &store,
            demi_core::context::SearchRequest {
                root_id,
                query,
                agent_id: agent,
                after,
                through,
                limit,
            },
        )
        .await
        .map_err(|_| anyhow::anyhow!("search operation failed")),
        CliCommand::Context { command } => context::run(&store, command).await,
        CliCommand::Resources { command } => resources::apply(&store, command).await,
        CliCommand::Effects {
            agent,
            after,
            limit,
        } => print_effects(&store, agent.as_deref(), after, limit).await,
        CliCommand::Recover => recover(&store).await,
        CliCommand::CloseNativeCall {
            invocation_id,
            evidence,
            confirm: _,
        } => close_native_call(&store, &invocation_id, &evidence).await,
        CliCommand::CloseApprovalCall {
            invocation_id,
            evidence,
            confirm: _,
        } => approval_closure::run(&store, &invocation_id, &evidence).await,
        CliCommand::ResolveEffect {
            invocation_id,
            resolution,
            evidence,
            confirm: _,
        } => resolve_effect(&store, &invocation_id, resolution.into(), &evidence).await,
    }
}

fn validate_effect_page(after: i64, limit: usize) -> Result<()> {
    ensure!(after >= 0, "--after must be nonnegative");
    ensure!(
        (1..=100).contains(&limit),
        "--limit must be between 1 and 100"
    );
    Ok(())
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
    let agents = store.local_client().agents().await?;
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
        .local_client()
        .snapshot(agent_id)
        .await
        .with_context(|| format!("loading agent {agent_id}"))?;
    print_snapshot(&snapshot.snapshot);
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

async fn print_search(store: &Store, request: demi_core::context::SearchRequest) -> Result<()> {
    use std::io::Write;
    let page = store.local_client().search_page(request).await?;
    let mut out = std::io::stdout().lock();
    serde_json::to_writer(&mut out, &page)?;
    writeln!(out)?;
    out.flush()?;
    Ok(())
}

async fn print_effects(
    store: &Store,
    agent_id: Option<&str>,
    after: i64,
    limit: usize,
) -> Result<()> {
    let invocations = match agent_id {
        Some(agent_id) => store.invocations(agent_id, after, limit).await?,
        None => store.unresolved_invocations(after, limit).await?,
    };
    for invocation in invocations {
        print_invocation(&invocation)?;
    }
    Ok(())
}

fn print_invocation(invocation: &Invocation) -> Result<()> {
    println!("{}", serde_json::to_string(invocation)?);
    Ok(())
}

async fn recover(store: &Store) -> Result<()> {
    let count = store.recover().await?;
    println!("Classified {count} interrupted agent run(s); no external effects were replayed.");
    Ok(())
}

async fn close_native_call(store: &Store, invocation_id: &str, evidence: &str) -> Result<()> {
    eprintln!(
        "Warning: closure records a missing result only; it does not verify the effect, replay the call, or retry the agent. Use recover first. Do not include credentials or secrets."
    );
    let invocation = store
        .close_interrupted_native(invocation_id, evidence)
        .await?;
    print_invocation(&invocation)
}

async fn resolve_effect(
    store: &Store,
    invocation_id: &str,
    resolution: Resolution,
    evidence: &str,
) -> Result<()> {
    eprintln!(
        "Warning: operator evidence is an assertion only; it does not roll back or externally verify the effect. Do not include credentials or secrets."
    );
    let invocation = store
        .reconcile_invocation(invocation_id, resolution, evidence)
        .await?;
    print_invocation(&invocation)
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
    let client = store.local_client();
    // Runtime::start performs conservative recovery before this inspection. It never
    // automatically retries a provider call that may have completed or incurred cost.
    let needs_attention = client
        .agents()
        .await?
        .iter()
        .filter(|agent| agent.state == AgentState::NeedsAttention)
        .count();

    let root = client
        .submit(
            &command_id(),
            Command::CreateRoot {
                name: "demo-root".to_owned(),
            },
        )
        .await?;
    let client = client.for_root(&root.agent_id).await?;
    let child = client
        .submit(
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
            let child_snapshot = client.snapshot(&child.agent_id).await?.snapshot;
            let root_snapshot = client.snapshot(&root.agent_id).await?.snapshot;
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

    let hits = client.search(&root.agent_id, "milestone", 20).await?;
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
        AgentState::WaitingChild => "waiting_child",
        AgentState::WaitingApproval => "waiting_approval",
        AgentState::Cancelled => "cancelled",
        AgentState::NeedsAttention => "needs_attention",
    }
}

#[cfg(test)]
mod tests {
    use super::{state_label, validate_effect_page};
    use demi_core::AgentState;

    #[test]
    fn state_labels_match_contract_wire_names() {
        assert_eq!(state_label(AgentState::WaitingInput), "waiting_input");
        assert_eq!(state_label(AgentState::WaitingApproval), "waiting_approval");
        assert_eq!(state_label(AgentState::NeedsAttention), "needs_attention");
    }

    #[test]
    fn effect_pages_are_validated_before_database_open() {
        assert!(validate_effect_page(0, 1).is_ok());
        assert!(validate_effect_page(0, 100).is_ok());
        assert!(validate_effect_page(-1, 10).is_err());
        assert!(validate_effect_page(0, 0).is_err());
        assert!(validate_effect_page(0, 101).is_err());
    }
}
