//! Public product surface: paused TUI launch/resume and essential configuration only.
use anyhow::{Result, ensure};
use clap::{Parser, ValueEnum};
use demi_core::{Provider, ScriptedProvider, Store};
use std::{sync::Arc, time::Duration};
mod model_config;
mod resource_runtime;
mod tui;

#[derive(Debug, Parser)]
#[command(
    name = "demi",
    version,
    about = "Conversation-first coding TUI. Opens current-version sessions paused; input or /resume explicitly continues work."
)]
struct Cli {
    /// SQLite state path. Existing unsupported formats are preserved, never converted or deleted.
    #[arg(long, default_value = ".demi/context.sqlite")]
    db: std::path::PathBuf,
    /// Explicit provider/network choice; scripted is deterministic and zero-network.
    #[arg(long,value_enum,default_value_t=CliProvider::Scripted)]
    provider: CliProvider,
    /// Eligible canonical/fuzzy model identity; session-only override.
    #[arg(long)]
    model: Option<String>,
    /// User model-pool JSON (otherwise XDG_CONFIG_HOME/demi/models.json or HOME/.config/demi/models.json).
    #[arg(long)]
    model_config: Option<std::path::PathBuf>,
    /// Session-only default-preset override; configuration is not rewritten.
    #[arg(long)]
    session_default_model: Option<String>,
    /// Session-only cheap-preset override; configuration is not rewritten.
    #[arg(long)]
    session_cheap_model: Option<String>,
    /// Initial configured preset.
    #[arg(long,value_enum,default_value_t=CliModelPreset::Default)]
    model_preset: CliModelPreset,
    /// Exact supported thinking constraint; unsupported modes fail, never downgrade.
    #[arg(long, value_enum)]
    thinking: Option<CliThinkingLevel>,
    /// Minimum user-configured model context metadata; not a verified token guarantee.
    #[arg(long)]
    minimum_context_window: Option<u32>,
    /// Concurrent background turns; advisors count, foreground has an independent slot.
    #[arg(long,default_value_t=4,value_parser=clap::value_parser!(u32).range(1..=32))]
    max_workers: u32,
    /// Maximum assignment batch (finite session limit, not a dollar budget).
    #[arg(long,default_value_t=4,value_parser=clap::value_parser!(u32).range(1..=32))]
    max_fanout: u32,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum CliProvider {
    Scripted,
    Openai,
    /// ChatGPT subscription (Codex Responses); sign in inside the TUI with /login.
    Codex,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum CliModelPreset {
    Default,
    Cheap,
}
impl From<CliModelPreset> for demi_provider::model_pool::ModelPreset {
    fn from(v: CliModelPreset) -> Self {
        match v {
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
    fn from(v: CliThinkingLevel) -> Self {
        match v {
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
async fn main() {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(e) => {
            if matches!(
                e.kind(),
                clap::error::ErrorKind::DisplayHelp | clap::error::ErrorKind::DisplayVersion
            ) {
                let _ = e.print();
                std::process::exit(0)
            }
            eprintln!("Invalid launch options; run demi --help.");
            std::process::exit(2)
        }
    };
    if let Err(error) = run(cli).await {
        eprintln!("{error}");
        std::process::exit(1)
    }
}
async fn run(cli: Cli) -> Result<()> {
    if let Some(parent) = cli.db.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).map_err(|_| {
            anyhow::anyhow!("Database directory unavailable; no files were deleted.")
        })?;
    }
    let store=Store::open(&cli.db).await.map_err(|error|if error.to_string().contains("unsupported") {anyhow::anyhow!("Unsupported database format; choose new disposable state with --db PATH. Existing files were not converted or deleted.")}else{anyhow::anyhow!("Database unavailable or already open; close its other Demi session and check --db PATH. No files were deleted.")})?;
    let mut routed = None;
    let mut codex_auth = None;
    let provider: Arc<dyn Provider> = match cli.provider {
        CliProvider::Scripted => {
            ensure!(
                cli.model.is_none()
                    && cli.model_config.is_none()
                    && cli.session_default_model.is_none()
                    && cli.session_cheap_model.is_none()
                    && cli.model_preset == CliModelPreset::Default
                    && cli.thinking.is_none()
                    && cli.minimum_context_window.is_none(),
                "Model configuration options require --provider openai or codex; scripted is a zero-network fixture."
            );
            Arc::new(ScriptedProvider::new(Duration::from_millis(250)))
        }
        CliProvider::Openai | CliProvider::Codex => {
            let codex = cli.provider == CliProvider::Codex;
            let available = !codex && std::env::var_os("OPENAI_API_KEY").is_some();
            ensure!(
                codex || available,
                "OpenAI configuration unavailable; supply an eligible --model-config pool and OPENAI_API_KEY. Credential values are never printed."
            );
            let router = model_config::prepare_session_router(
                cli.model_config.as_deref(),
                demi_provider::model_pool::ProviderAvailability {
                    openai: available,
                    codex,
                },
                cli.session_default_model.as_deref(),
                cli.session_cheap_model.as_deref(),
            )
            .map_err(|e| anyhow::anyhow!(e.to_string()))?;
            let selection = model_config::select_startup_model(
                &router,
                cli.model_preset.into(),
                cli.model.as_deref(),
                cli.thinking.map(Into::into),
                cli.minimum_context_window,
            )
            .map_err(|e| anyhow::anyhow!(e.to_string()))?;
            let mut preset = cli.model_preset.into();
            if cli.model.is_some() {
                use demi_provider::model_pool::ModelPreset;
                let other = if preset == ModelPreset::Default {
                    ModelPreset::Cheap
                } else {
                    ModelPreset::Default
                };
                if router.effective_preset(other).canonical_id() == selection.canonical_id() {
                    preset = other
                } else {
                    router
                        .set_session_override(preset, selection.canonical_id())
                        .map_err(|e| anyhow::anyhow!(e.to_string()))?;
                }
            }
            if codex {
                codex_auth = Some(
                    demi_provider::codex::auth::CodexAuth::from_env()
                        .map_err(anyhow::Error::msg)?,
                );
            }
            let mut adapters = std::collections::HashMap::new();
            for entry in router.registry().models() {
                let adapter: Arc<dyn Provider> = if let Some(auth) = &codex_auth {
                    Arc::new(
                        demi_provider::codex::CodexProvider::new(entry.model_id(), auth.clone())
                            .map_err(|_| {
                                anyhow::anyhow!("Codex model configuration unavailable.")
                            })?,
                    )
                } else {
                    Arc::new(demi_provider::OpenAiProvider::from_env(entry.model_id()).map_err(|_|anyhow::anyhow!("OpenAI provider configuration unavailable; verify credentials without sharing their values."))?)
                };
                adapters.insert(entry.canonical_id().to_owned(), adapter);
            }
            let provider = Arc::new(demi_provider::routing::RoutedProvider::new(
                router,
                adapters,
                preset,
                demi_core::tasks::TaskModelRequest {
                    thinking: cli
                        .thinking
                        .map(|v| demi_provider::model_pool::ThinkingLevel::from(v).to_string()),
                    minimum_context_window: cli.minimum_context_window,
                    ..Default::default()
                },
            )?);
            routed = Some(provider.clone());
            provider
        }
    };
    tui::run(
        store,
        provider,
        routed,
        codex_auth,
        demi_core::tasks::WorkerLimits {
            concurrent: cli.max_workers,
            fanout: cli.max_fanout,
        },
    )
    .await
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn default_launch_and_configuration_parse_without_admin_subcommands() {
        let cli = Cli::try_parse_from(["demi"]).unwrap();
        assert_eq!(cli.provider, CliProvider::Scripted);
        assert_eq!(cli.max_workers, 4);
        assert!(
            Cli::try_parse_from([
                "demi",
                "--provider",
                "openai",
                "--model",
                "fixture",
                "--max-workers",
                "2"
            ])
            .is_ok()
        );
        for command in [
            "tui",
            "demo",
            "agents",
            "transcript",
            "search",
            "context",
            "resources",
            "recover",
            "effects",
            "resolve-effect",
            "register-workspace",
            "grant-workspace",
            "grant-write-workspace",
            "grant-process-workspace",
            "check-write-workspace",
            "review-file-edit",
            "dispatch-file-edit",
            "review-process",
            "dispatch-process",
            "close-native-call",
            "close-approval-call",
        ] {
            assert!(
                Cli::try_parse_from(["demi", command]).is_err(),
                "retired command {command} still parses"
            );
        }
    }
}
