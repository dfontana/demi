//! Explicit-owner consumer for the native DMI-013 catalog. This is intentionally
//! offline: discovery/listing never loads instructions, and apply only sends one
//! explicitly selected item through the local-owner Client as ordinary user input.
use std::{
    collections::BTreeMap,
    fs::File,
    io::{Read, Write},
    path::{Path, PathBuf},
};

use anyhow::{Result, anyhow, ensure};
use clap::Subcommand;
use demi_core::{Store, client::ClientCommand, provider::MAX_ORDINARY_MESSAGE_BYTES};
use demi_resources::{
    CatalogError, DiscoveryPolicy, MAX_SOURCES, MAX_TEMPLATE_VARIABLE_BYTES,
    MAX_TEMPLATE_VARIABLES, ResourceCatalog, ResourceDiagnostic, ResourceDiagnosticCode,
    ResourceKind, ResourceMetadata, ResourceScope, SourceConfig, SourceTrust, UntrustedContent,
};
use serde::{
    Deserialize, Serialize,
    de::{self, MapAccess, SeqAccess, Visitor},
};

const MAX_SOURCE_CONFIG_BYTES: usize = 32 * 1024;
const MAX_VARIABLES_FILE_BYTES: usize = 256 * 1024;
const MAX_DISCOVERY_JSON_BYTES: usize = 512 * 1024;
const DISCOVERY_ERROR: &str = "resource discovery unavailable";
const APPLY_ERROR: &str =
    "resource application unavailable; inspect saved state before resubmitting";
const OUTPUT_ERROR: &str =
    "resource input accepted; inspect the agent transcript before resubmitting";
const APPLY_SUMMARY: &[u8] =
    b"Resource input accepted; inspect the agent transcript for its status.\n";

#[derive(Debug, Subcommand)]
pub enum ResourcesCommand {
    /// List escaped JSON metadata/diagnostics only; bodies are not selected, returned, or stored.
    List {
        /// Absolute JSON file explicitly naming every resource source; no ambient discovery.
        #[arg(long, required = true)]
        sources: PathBuf,
    },
    /// Explicitly send exactly one selected skill or rendered prompt as untrusted owner input.
    /// This does not start a provider or grant authority. Close TUI first; Send may ready an agent.
    Apply {
        /// Stable Client idempotency key. Changed resource content under this key conflicts.
        command_id: String,
        /// One existing agent; selection is not inherited by children.
        agent_id: String,
        /// Absolute JSON file explicitly naming every resource source.
        #[arg(long, required = true)]
        sources: PathBuf,
        /// Select exactly one discovered skill.
        #[arg(long, conflicts_with = "prompt", required_unless_present = "prompt")]
        skill: Option<String>,
        /// Select exactly one discovered prompt template; requires a JSON --variables file.
        #[arg(
            long,
            conflicts_with = "skill",
            required_unless_present = "skill",
            requires = "variables"
        )]
        prompt: Option<String>,
        /// Absolute bounded JSON object mapping template identifiers to string values.
        #[arg(long, requires = "prompt")]
        variables: Option<PathBuf>,
        /// Confirm this explicit local owner-input submission; no effect is authorized.
        #[arg(long, required = true)]
        confirm: bool,
    },
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SourcesDocument {
    #[serde(deserialize_with = "deserialize_sources")]
    sources: Vec<SourceDefinition>,
    #[serde(default)]
    include_untrusted_sources: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SourceDefinition {
    id: String,
    kind: ConfigResourceKind,
    scope: ConfigResourceScope,
    trust: ConfigSourceTrust,
    root: PathBuf,
    enabled: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ConfigResourceKind {
    Skill,
    PromptTemplate,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ConfigResourceScope {
    Global,
    Project,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ConfigSourceTrust {
    Trusted,
    Untrusted,
}

fn deserialize_sources<'de, D>(
    deserializer: D,
) -> std::result::Result<Vec<SourceDefinition>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    struct SourcesVisitor;

    impl<'de> Visitor<'de> for SourcesVisitor {
        type Value = Vec<SourceDefinition>;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("a bounded array of resource source definitions")
        }

        fn visit_seq<A>(self, mut sequence: A) -> std::result::Result<Self::Value, A::Error>
        where
            A: SeqAccess<'de>,
        {
            let capacity = sequence.size_hint().unwrap_or(0).min(MAX_SOURCES);
            let mut sources = Vec::with_capacity(capacity);
            while let Some(source) = sequence.next_element()? {
                if sources.len() == MAX_SOURCES {
                    return Err(de::Error::custom("too many resource sources"));
                }
                sources.push(source);
            }
            Ok(sources)
        }
    }

    deserializer.deserialize_seq(SourcesVisitor)
}

struct StrictVariables(BTreeMap<String, String>);

impl<'de> Deserialize<'de> for StrictVariables {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct VariablesVisitor;

        impl<'de> Visitor<'de> for VariablesVisitor {
            type Value = StrictVariables;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a bounded JSON object of identifier-to-string variables")
            }

            fn visit_map<A>(self, mut map: A) -> std::result::Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                let mut variables = BTreeMap::new();
                let mut total_bytes = 0usize;
                while let Some((name, value)) = map.next_entry::<String, String>()? {
                    if variables.contains_key(&name) {
                        return Err(de::Error::custom("duplicate template variable"));
                    }
                    if value.len() > MAX_TEMPLATE_VARIABLE_BYTES {
                        return Err(de::Error::custom("invalid template variable"));
                    }
                    total_bytes = total_bytes
                        .checked_add(name.len())
                        .and_then(|size| size.checked_add(value.len()))
                        .ok_or_else(|| de::Error::custom("template variables exceed limit"))?;
                    if variables.len() == MAX_TEMPLATE_VARIABLES
                        || total_bytes > MAX_VARIABLES_FILE_BYTES
                    {
                        return Err(de::Error::custom("template variables exceed limit"));
                    }
                    variables.insert(name, value);
                }
                Ok(StrictVariables(variables))
            }
        }

        deserializer.deserialize_map(VariablesVisitor)
    }
}

#[derive(Serialize)]
struct DiscoveryOutput<'a> {
    catalog_generation: u64,
    resources: &'a [ResourceMetadata],
    diagnostics: Vec<DiagnosticOutput<'a>>,
}

#[derive(Serialize)]
struct DiagnosticOutput<'a> {
    source_id: &'a str,
    relative_path: Option<&'a str>,
    code: ResourceDiagnosticCode,
    message: &'static str,
    shadowed_by: Option<&'a str>,
}

#[derive(Serialize)]
struct ResourceInput<'a> {
    schema_version: u32,
    content: &'a UntrustedContent,
}

enum Selection {
    Skill(String),
    Prompt { name: String, variables: PathBuf },
}

pub async fn list(sources_path: PathBuf) -> Result<()> {
    tokio::task::spawn_blocking(move || {
        let result = discovery_json(&sources_path).and_then(|bytes| {
            let mut stdout = std::io::stdout().lock();
            stdout.write_all(&bytes)?;
            stdout.flush()?;
            Ok(())
        });
        result.map_err(|_| anyhow!(DISCOVERY_ERROR))
    })
    .await
    .map_err(|_| anyhow!(DISCOVERY_ERROR))?
}

pub async fn apply(store: &Store, command: ResourcesCommand) -> Result<()> {
    let ResourcesCommand::Apply {
        command_id,
        agent_id,
        sources,
        skill,
        prompt,
        variables,
        confirm: _,
    } = command
    else {
        return Err(anyhow!(DISCOVERY_ERROR));
    };
    let selection = match (skill, prompt, variables) {
        (Some(skill), None, None) => Selection::Skill(skill),
        (None, Some(prompt), Some(variables)) => Selection::Prompt {
            name: prompt,
            variables,
        },
        _ => return Err(anyhow!(APPLY_ERROR)),
    };
    let payload = tokio::task::spawn_blocking(move || selected_input(&sources, selection))
        .await
        .map_err(|_| anyhow!(APPLY_ERROR))?
        .map_err(|_| anyhow!(APPLY_ERROR))?;
    let text = String::from_utf8(payload).map_err(|_| anyhow!(APPLY_ERROR))?;

    // The local-owner Client command is durable/idempotent. It is ordinary user input;
    // no provider, runtime, recovery, scheduling, approval, grant, or effect host is created.
    store
        .local_client()
        .submit(
            &command_id,
            ClientCommand::Send {
                target_id: agent_id,
                text,
            },
        )
        .await
        .map_err(|_| anyhow!(APPLY_ERROR))?;

    tokio::task::spawn_blocking(|| {
        let mut stdout = std::io::stdout().lock();
        stdout.write_all(APPLY_SUMMARY)?;
        stdout.flush()
    })
    .await
    .map_err(|_| anyhow!(OUTPUT_ERROR))?
    .map_err(|_| anyhow!(OUTPUT_ERROR))
}

fn discovery_json(sources_path: &Path) -> anyhow::Result<Vec<u8>> {
    let catalog = load_catalog(sources_path)?;
    let diagnostics = catalog
        .diagnostics()
        .iter()
        .map(diagnostic_output)
        .collect();
    let output = DiscoveryOutput {
        catalog_generation: catalog.generation(),
        resources: catalog.resources(),
        diagnostics,
    };
    let mut bytes = serde_json::to_vec(&output)?;
    ensure!(
        bytes.len() < MAX_DISCOVERY_JSON_BYTES,
        "resource metadata output exceeds limit"
    );
    bytes.push(b'\n');
    Ok(bytes)
}

fn diagnostic_output(diagnostic: &ResourceDiagnostic) -> DiagnosticOutput<'_> {
    DiagnosticOutput {
        source_id: &diagnostic.source_id,
        relative_path: diagnostic.relative_path.as_deref(),
        code: diagnostic.code,
        message: diagnostic.message(),
        shadowed_by: diagnostic.shadowed_by.as_deref(),
    }
}

fn selected_input(sources_path: &Path, selection: Selection) -> anyhow::Result<Vec<u8>> {
    let catalog = load_catalog(sources_path)?;
    let content = match selection {
        Selection::Skill(name) => catalog.select_skill(&name)?.instructions().clone(),
        Selection::Prompt { name, variables } => {
            let variables = load_variables(&variables)?;
            catalog.select_prompt_template(&name)?.render(&variables)?
        }
    };
    let bytes = serde_json::to_vec(&ResourceInput {
        schema_version: 1,
        content: &content,
    })?;
    ensure!(
        bytes.len() <= MAX_ORDINARY_MESSAGE_BYTES,
        "selected resource exceeds ordinary-message limit"
    );
    Ok(bytes)
}

fn load_catalog(path: &Path) -> anyhow::Result<ResourceCatalog> {
    let bytes = read_absolute_regular(path, MAX_SOURCE_CONFIG_BYTES)?;
    let document: SourcesDocument = serde_json::from_slice(&bytes)?;
    let sources = document
        .sources
        .into_iter()
        .map(|source| {
            let kind = match source.kind {
                ConfigResourceKind::Skill => ResourceKind::Skill,
                ConfigResourceKind::PromptTemplate => ResourceKind::PromptTemplate,
            };
            let scope = match source.scope {
                ConfigResourceScope::Global => ResourceScope::Global,
                ConfigResourceScope::Project => ResourceScope::Project,
            };
            let trust = match source.trust {
                ConfigSourceTrust::Trusted => SourceTrust::Trusted,
                ConfigSourceTrust::Untrusted => SourceTrust::Untrusted,
            };
            let config = SourceConfig::new(source.id, kind, scope, trust, source.root);
            if source.enabled {
                config
            } else {
                config.disabled()
            }
        })
        .collect();
    let policy = if document.include_untrusted_sources {
        DiscoveryPolicy::include_untrusted()
    } else {
        DiscoveryPolicy::exclude_untrusted()
    };
    ResourceCatalog::load(sources, policy).map_err(|error: CatalogError| anyhow!(error))
}

fn load_variables(path: &Path) -> anyhow::Result<BTreeMap<String, String>> {
    let bytes = read_absolute_regular(path, MAX_VARIABLES_FILE_BYTES)?;
    let variables: StrictVariables = serde_json::from_slice(&bytes)?;
    Ok(variables.0)
}

fn read_absolute_regular(path: &Path, limit: usize) -> anyhow::Result<Vec<u8>> {
    ensure!(path.is_absolute(), "input path must be absolute");
    ensure!(
        std::fs::symlink_metadata(path)?.file_type().is_file(),
        "input path must name a regular file"
    );
    let file = File::open(path)?;
    let metadata = file.metadata()?;
    ensure!(metadata.is_file(), "input must be a regular file");
    ensure!(metadata.len() <= limit as u64, "input exceeds limit");
    let mut bytes = Vec::with_capacity((metadata.len() as usize).min(limit));
    file.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= limit, "input exceeds limit");
    Ok(bytes)
}
