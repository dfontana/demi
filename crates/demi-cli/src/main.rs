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
mod effect_dispatch;
mod model_config;
mod process_dispatch;
#[cfg(test)]
mod process_dispatch_tests;
mod process_grants;
#[cfg(test)]
mod process_host_tests;
mod process_review;
#[cfg(test)]
mod read_host_tests;
mod resource_runtime;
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
    /// Open the interactive Ratatui frontend; the built-in scripted provider remains the default.
    Tui {
        /// Opt-in real provider; default is the deterministic fixture.
        #[arg(long, value_enum, default_value_t = CliProvider::Scripted)]
        provider: CliProvider,
        /// Explicit canonical/fuzzy model identity (overrides --model-preset); otherwise use that configured preset.
        #[arg(long)]
        model: Option<String>,
        /// User JSON model pool and default/cheap presets (default: $XDG_CONFIG_HOME/demi/models.json or $HOME/.config/demi/models.json).
        #[arg(long = "model-config")]
        model_config: Option<std::path::PathBuf>,
        /// Session-only default-preset override; never rewrites model configuration.
        #[arg(long = "session-default-model")]
        session_default_model: Option<String>,
        /// Session-only cheap-preset override; never rewrites model configuration.
        #[arg(long = "session-cheap-model")]
        session_cheap_model: Option<String>,
        /// Select the default or explicitly configured cheap preset for this TUI startup.
        #[arg(long = "model-preset", value_enum, default_value_t = CliModelPreset::Default)]
        model_preset: CliModelPreset,
        /// Require an exact adapter-supported thinking mode; never silently downgrade.
        #[arg(long, value_enum)]
        thinking: Option<CliThinkingLevel>,
        /// Require configured model context metadata at least this many tokens.
        #[arg(long = "minimum-context-window")]
        minimum_context_window: Option<u32>,
        /// Concurrent background turns (advisors count); foreground has its own slot.
        #[arg(long, default_value_t = 4, value_parser = clap::value_parser!(u32).range(1..=32))]
        max_workers: u32,
        /// Maximum assignment batch; user-approved session increases are capped at 32.
        #[arg(long, default_value_t = 4, value_parser = clap::value_parser!(u32).range(1..=32))]
        max_fanout: u32,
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
    /// Inspect one agent's independent Process eligibility as JSON. Close TUI first.
    ProcessWorkspaceGrant { agent_id: String },
    /// Grant a freshly validated registered Process scope, not per-request consent.
    GrantProcessWorkspace {
        agent_id: String,
        scope: String,
        #[arg(long, required = true)]
        confirm: bool,
    },
    /// Revoke Process only, even with a missing root; advances only its epoch.
    RevokeProcessWorkspace {
        agent_id: String,
        #[arg(long, required = true)]
        confirm: bool,
    },
    /// Private offline review with three separate required acknowledgments. Close TUI first.
    ReviewProcess { approval_id: String },
    /// Dispatch one exact approved Process offline; no provider or recovery. Close TUI first.
    /// No automatic retry, follow-up, or rollback; output may contain sensitive untrusted data.
    DispatchProcess {
        approval_id: String,
        #[arg(long = "process-workspace", value_name = "SCOPE")]
        process_workspace: String,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum CliModelPreset {
    Default,
    Cheap,
}

impl From<CliModelPreset> for demi_provider::model_pool::ModelPreset {
    fn from(value: CliModelPreset) -> Self {
        match value {
            CliModelPreset::Default => Self::Default,
            CliModelPreset::Cheap => Self::Cheap,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum CliThinkingLevel {
    Off,
    Minimal,
    Low,
    Medium,
    High,
    #[value(name = "xhigh")]
    Xhigh,
    Max,
}

impl From<CliThinkingLevel> for demi_provider::model_pool::ThinkingLevel {
    fn from(value: CliThinkingLevel) -> Self {
        match value {
            CliThinkingLevel::Off => Self::Off,
            CliThinkingLevel::Minimal => Self::Minimal,
            CliThinkingLevel::Low => Self::Low,
            CliThinkingLevel::Medium => Self::Medium,
            CliThinkingLevel::High => Self::High,
            CliThinkingLevel::Xhigh => Self::Xhigh,
            CliThinkingLevel::Max => Self::Max,
        }
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::try_parse().unwrap_or_else(|error| {
        let approval_closure = approval_closure::requested("close-approval-call");
        let write_dispatch = approval_closure::requested("dispatch-file-edit");
        let process = [
            "process-workspace-grant",
            "grant-process-workspace",
            "revoke-process-workspace",
            "review-process",
            "dispatch-process",
        ]
        .into_iter()
        .any(approval_closure::requested);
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
            || write_check
            || process)
            && !matches!(
                error.kind(),
                clap::error::ErrorKind::DisplayHelp | clap::error::ErrorKind::DisplayVersion
            )
        {
            if process {
                eprintln!("invalid process arguments; use --help");
            } else if write_dispatch {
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
    let process = is_process_command(&cli.command);
    let review = matches!(&cli.command, CliCommand::ReviewFileEdit { .. });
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
        || process
        || review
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
    let store = if is_process_command(&cli.command) {
        opening.map_err(|_| anyhow::anyhow!("process command database unavailable"))?
    } else if matches!(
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
            model_config,
            session_default_model,
            session_cheap_model,
            model_preset,
            thinking,
            minimum_context_window,
            max_workers,
            max_fanout,
        } => {
            let mut routed = None;
            let provider: Arc<dyn Provider> = match provider {
                CliProvider::Scripted => {
                    ensure!(
                        model.is_none()
                            && model_config.is_none()
                            && session_default_model.is_none()
                            && session_cheap_model.is_none()
                            && model_preset == CliModelPreset::Default
                            && thinking.is_none()
                            && minimum_context_window.is_none(),
                        "model configuration options require --provider openai"
                    );
                    Arc::new(ScriptedProvider::new(Duration::from_millis(250)))
                }
                CliProvider::Openai => {
                    let available = std::env::var_os("OPENAI_API_KEY").is_some();
                    ensure!(
                        available,
                        "--provider openai requires --model or configured default/cheap presets from --model-config, plus OPENAI_API_KEY (credential values are never printed)"
                    );
                    let router = model_config::prepare_session_router(
                        model_config.as_deref(),
                        demi_provider::model_pool::ProviderAvailability { openai: available },
                        session_default_model.as_deref(),
                        session_cheap_model.as_deref(),
                    )
                    .map_err(|error| anyhow::anyhow!(error.to_string()))?;
                    let selection = model_config::select_startup_model(
                        &router,
                        model_preset.into(),
                        model.as_deref(),
                        thinking.map(Into::into),
                        minimum_context_window,
                    )
                    .map_err(|error| anyhow::anyhow!(error.to_string()))?;
                    let mut preset = model_preset.into();
                    if model.is_some() {
                        use demi_provider::model_pool::ModelPreset;
                        let other = if preset == ModelPreset::Default {
                            ModelPreset::Cheap
                        } else {
                            ModelPreset::Default
                        };
                        if router.effective_preset(other).canonical_id() == selection.canonical_id()
                        {
                            preset = other;
                        } else {
                            router
                                .set_session_override(preset, selection.canonical_id())
                                .map_err(|e| anyhow::anyhow!(e.to_string()))?;
                        }
                    }
                    let mut adapters = std::collections::HashMap::new();
                    for entry in router.registry().models() {
                        let adapter: Arc<dyn Provider> = Arc::new(demi_provider::OpenAiProvider::from_env(entry.model_id()).map_err(
                            |_| anyhow::anyhow!("OpenAI provider configuration unavailable; verify OPENAI_API_KEY without sharing its value"),
                        )?);
                        adapters.insert(entry.canonical_id().to_owned(), adapter);
                    }
                    let provider = Arc::new(demi_provider::routing::RoutedProvider::new(
                        router,
                        adapters,
                        preset,
                        demi_core::tasks::TaskModelRequest {
                            thinking: thinking.map(|v| {
                                demi_provider::model_pool::ThinkingLevel::from(v).to_string()
                            }),
                            minimum_context_window,
                            ..Default::default()
                        },
                    )?);
                    routed = Some(Arc::clone(&provider));
                    provider
                }
            };
            tui::run(
                store,
                provider,
                routed,
                demi_core::tasks::WorkerLimits {
                    concurrent: max_workers,
                    fanout: max_fanout,
                },
            )
            .await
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
        CliCommand::ProcessWorkspaceGrant { agent_id } => {
            process_grants::inspect(&store, &agent_id).await
        }
        CliCommand::GrantProcessWorkspace {
            agent_id,
            scope,
            confirm: _,
        } => process_grants::grant(&store, &agent_id, &scope).await,
        CliCommand::RevokeProcessWorkspace {
            agent_id,
            confirm: _,
        } => process_grants::revoke(&store, &agent_id).await,
        CliCommand::ReviewProcess { approval_id } => {
            process_review::run(&store, &approval_id).await
        }
        CliCommand::DispatchProcess {
            approval_id,
            process_workspace,
            confirm: _,
        } => process_dispatch::run(&store, &approval_id, &process_workspace).await,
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

fn is_process_command(command: &CliCommand) -> bool {
    matches!(
        command,
        CliCommand::ProcessWorkspaceGrant { .. }
            | CliCommand::GrantProcessWorkspace { .. }
            | CliCommand::RevokeProcessWorkspace { .. }
            | CliCommand::ReviewProcess { .. }
            | CliCommand::DispatchProcess { .. }
    )
}

/// Legacy registered-workspace startup helper retained only for isolated library
/// regression tests while DMI-042 retires those product paths.
#[cfg(test)]
async fn prepare_tui<F>(
    store: &Store,
    read: Option<&str>,
    write: Option<&str>,
    process: Option<&str>,
    policy_path: Option<&Path>,
    factory: F,
) -> Result<demi_workspace::startup::PreparedProcessStartup>
where
    F: FnOnce() -> Result<Arc<dyn Provider>>,
{
    ensure!(
        process.is_some() == policy_path.is_some(),
        "Process startup requires both --process-workspace and --process-policy"
    );
    let selected = read.or(write).or(process);
    ensure!(
        [read, write, process]
            .into_iter()
            .flatten()
            .all(|id| Some(id) == selected),
        "workspace startup scopes must match"
    );
    let policy = match policy_path {
        Some(path) => Some(
            demi_workspace::process::load_policy(path)
                .await
                .map_err(|_| anyhow::anyhow!("process startup policy unavailable"))?,
        ),
        None => None,
    };
    demi_workspace::startup::prepare_with_process(
        store,
        read,
        write,
        process.zip(policy.as_ref()),
        factory,
    )
    .await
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
    use super::{
        Cli, CliCommand, CliModelPreset, CliProvider, CliThinkingLevel, state_label,
        validate_effect_page,
    };
    use clap::Parser;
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

    #[test]
    fn tui_parser_exposes_session_model_configuration_without_changing_scripted_defaults() {
        let parsed = Cli::try_parse_from([
            "demi",
            "tui",
            "--provider",
            "openai",
            "--model-config",
            "/tmp/models.json",
            "--session-default-model",
            "pro",
            "--session-cheap-model",
            "lite",
            "--model-preset",
            "cheap",
            "--thinking",
            "high",
            "--minimum-context-window",
            "128000",
        ])
        .unwrap();
        let CliCommand::Tui {
            provider,
            model_config,
            session_default_model,
            session_cheap_model,
            model_preset,
            thinking,
            minimum_context_window,
            ..
        } = parsed.command
        else {
            panic!("expected TUI command");
        };
        assert_eq!(provider, CliProvider::Openai);
        assert_eq!(
            model_config.unwrap(),
            std::path::PathBuf::from("/tmp/models.json")
        );
        assert_eq!(session_default_model.as_deref(), Some("pro"));
        assert_eq!(session_cheap_model.as_deref(), Some("lite"));
        assert_eq!(model_preset, CliModelPreset::Cheap);
        assert_eq!(thinking, Some(CliThinkingLevel::High));
        assert_eq!(minimum_context_window, Some(128_000));

        let scripted = Cli::try_parse_from(["demi", "tui"]).unwrap();
        assert!(matches!(
            scripted.command,
            CliCommand::Tui {
                provider: CliProvider::Scripted,
                model_preset: CliModelPreset::Default,
                model: None,
                ..
            }
        ));
    }
}
