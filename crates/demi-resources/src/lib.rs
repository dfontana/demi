//! Native Markdown skill and prompt-template resources (DMI-040 foundation).
//!
//! Callers may build a catalog from explicit [`SourceConfig`] values or use
//! [`ResourceCatalog::discover`] with explicit user-home, user-config, and project roots. The
//! convenience discovery API reads no environment variables, does not infer the current
//! directory, and scans only its documented conventional directories. Discovery parses and
//! retains bounded YAML frontmatter from a bounded prefix read; skill bodies load on selection,
//! and companion files load only on an explicit relative-path read. Prompt templates render only
//! when the caller supplies values.
//! Resources are content, not handlers, provider policy, or executable extensions. The untrusted
//! marker preserves provenance but is not a prompt-injection defense: instructions may influence
//! an agent to use native actions already authorized by its host.
//!
//! A catalog is an immutable *discovery manifest* with a process-local generation. Reload
//! creates a new manifest and reopens its configured roots. The generation pins the discovered
//! source set and metadata, not an immutable filesystem image: selected instructions and each
//! later reference are individually read through `demi_workspace::Workspace`, and their exact
//! bytes are then retained in the returned value. The workspace layer pins roots, rejects
//! traversal, symlinks and hard links, and fails closed on unsupported platforms. Imported text
//! and descriptions are always marked untrusted, even for a source the owner labels trusted.

mod frontmatter;
mod template;

use std::{
    cmp::Ordering,
    collections::{BTreeMap, BTreeSet},
    fmt,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering as AtomicOrdering},
    },
};

use demi_workspace::{Workspace, readonly::permits_unprotected_path};
use serde::Serialize;

/// Maximum number of source definitions in one catalog snapshot.
pub const MAX_SOURCES: usize = 32;
/// Maximum directory entries examined in any configured source root.
pub const MAX_SOURCE_ENTRIES: usize = 512;
/// Maximum metadata files parsed across one catalog snapshot.
pub const MAX_METADATA_FILES: usize = 256;
/// Maximum prefix bytes read while locating frontmatter; bytes beyond its closing fence are
/// discarded.
pub const FRONTMATTER_LIMIT_BYTES: usize = 8 * 1024;
/// Maximum selected skill instructions or referenced file size.
pub const MAX_SKILL_CONTENT_BYTES: usize = 128 * 1024;
/// Maximum selected prompt-template body size.
pub const MAX_PROMPT_TEMPLATE_BYTES: usize = 64 * 1024;
/// Maximum supplied interpolation variables for one prompt-template render.
pub const MAX_TEMPLATE_VARIABLES: usize = 32;
/// Maximum size of one interpolation value.
pub const MAX_TEMPLATE_VARIABLE_BYTES: usize = 64 * 1024;
/// Maximum final rendered prompt size.
pub const MAX_RENDERED_PROMPT_BYTES: usize = 256 * 1024;

static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);

/// Resource kind is independent from a provider tool or executable component.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ResourceKind {
    Skill,
    PromptTemplate,
}

/// User-configured source scope. Project sources always override global sources by name/kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ResourceScope {
    Global,
    Project,
}

/// Owner-declared source trust. This label is provenance, not proof that imported instructions
/// are safe or permission to use tools, files, secrets, providers, or processes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceTrust {
    Trusted,
    Untrusted,
}

/// Explicit configuration for one directory of skills or prompt Markdown files.
#[derive(Clone)]
pub struct SourceConfig {
    id: String,
    kind: ResourceKind,
    scope: ResourceScope,
    trust: SourceTrust,
    root: PathBuf,
    enabled: bool,
}

impl SourceConfig {
    pub fn new(
        id: impl Into<String>,
        kind: ResourceKind,
        scope: ResourceScope,
        trust: SourceTrust,
        root: PathBuf,
    ) -> Self {
        Self {
            id: id.into(),
            kind,
            scope,
            trust,
            root,
            enabled: true,
        }
    }

    /// Disabled sources are retained as configuration but are not opened or enumerated.
    pub fn disabled(mut self) -> Self {
        self.enabled = false;
        self
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn kind(&self) -> ResourceKind {
        self.kind
    }

    pub fn scope(&self) -> ResourceScope {
        self.scope
    }

    pub fn trust(&self) -> SourceTrust {
        self.trust
    }

    pub fn root(&self) -> &std::path::Path {
        &self.root
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }
}

/// Discovery policy. Untrusted sources are excluded by default; enabling them does not change
/// the untrusted marker attached to descriptions, instructions, rendered prompts, or references.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DiscoveryPolicy {
    pub include_untrusted_sources: bool,
}

impl DiscoveryPolicy {
    pub const fn exclude_untrusted() -> Self {
        Self {
            include_untrusted_sources: false,
        }
    }

    pub const fn include_untrusted() -> Self {
        Self {
            include_untrusted_sources: true,
        }
    }
}

/// Explicit roots used by [`ResourceCatalog::discover`].
///
/// The caller selects each root; this type never reads `HOME`, XDG variables, or the process
/// working directory. Under `user_home`, discovery checks `.agents/skills`. Under
/// `user_config_root`, it checks `demi/prompts` (for example, `$XDG_CONFIG_HOME/demi/prompts`).
/// Under `project_root`, it checks `.agents/skills`, `.pi/skills`, and `.pi/prompts` only. It
/// does not recursively search unrelated directories.
#[derive(Debug, Clone, Default)]
pub struct DiscoveryRoots {
    /// Explicit home directory for user-level Agent Skills.
    pub user_home: Option<PathBuf>,
    /// Explicit configuration root; Demi prompts live in its `demi/prompts` child.
    pub user_config_root: Option<PathBuf>,
    /// Explicit project/repository root; only the conventional children above are inspected.
    pub project_root: Option<PathBuf>,
}

impl DiscoveryRoots {
    pub fn new(
        user_home: Option<PathBuf>,
        user_config_root: Option<PathBuf>,
        project_root: Option<PathBuf>,
    ) -> Self {
        Self {
            user_home,
            user_config_root,
            project_root,
        }
    }
}

/// Provenance copied onto every selected instruction, rendered prompt, or reference.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ResourceProvenance {
    source_id: String,
    kind: ResourceKind,
    scope: ResourceScope,
    source_trust: SourceTrust,
    relative_path: String,
    resource_name: String,
    snapshot_generation: u64,
}

impl ResourceProvenance {
    fn new(
        source_id: impl Into<String>,
        kind: ResourceKind,
        scope: ResourceScope,
        source_trust: SourceTrust,
        relative_path: impl Into<String>,
        resource_name: impl Into<String>,
        snapshot_generation: u64,
    ) -> Self {
        Self {
            source_id: source_id.into(),
            kind,
            scope,
            source_trust,
            relative_path: relative_path.into(),
            resource_name: resource_name.into(),
            snapshot_generation,
        }
    }

    pub fn source_id(&self) -> &str {
        &self.source_id
    }

    pub fn kind(&self) -> ResourceKind {
        self.kind
    }

    pub fn scope(&self) -> ResourceScope {
        self.scope
    }

    pub fn source_trust(&self) -> SourceTrust {
        self.source_trust
    }

    /// Path relative to the configured source root; no ambient root pathname is exposed.
    pub fn relative_path(&self) -> &str {
        &self.relative_path
    }

    pub fn resource_name(&self) -> &str {
        &self.resource_name
    }

    /// Process-local immutable catalog-manifest generation; not a content hash or durable ID.
    pub fn snapshot_generation(&self) -> u64 {
        self.snapshot_generation
    }
}

/// Bounded, frontmatter-only discovery metadata. Descriptions are source-controlled and marked
/// untrusted just like selected bodies.
#[derive(Clone, Serialize)]
pub struct ResourceMetadata {
    kind: ResourceKind,
    name: String,
    description: String,
    provenance: ResourceProvenance,
    untrusted: bool,
}

impl ResourceMetadata {
    pub fn kind(&self) -> ResourceKind {
        self.kind
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn description(&self) -> &str {
        &self.description
    }

    pub fn provenance(&self) -> &ResourceProvenance {
        &self.provenance
    }

    pub const fn is_untrusted(&self) -> bool {
        self.untrusted
    }
}

/// Content selected explicitly by the caller. The marker and provenance are serialized together
/// so a later provider-context adapter cannot accidentally receive bare resource text by default.
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct UntrustedContent {
    text: String,
    provenance: ResourceProvenance,
    untrusted: bool,
}

impl UntrustedContent {
    fn new(text: String, provenance: ResourceProvenance) -> Self {
        Self {
            text,
            provenance,
            untrusted: true,
        }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn provenance(&self) -> &ResourceProvenance {
        &self.provenance
    }

    pub const fn is_untrusted(&self) -> bool {
        self.untrusted
    }
}

/// Actionable, content-free discovery diagnostic.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ResourceDiagnosticCode {
    SourceUnavailable,
    SourceEnumerationDenied,
    MetadataUnavailable,
    MissingFrontmatter,
    FrontmatterTooLarge,
    InvalidFrontmatterUtf8,
    MalformedFrontmatter,
    InvalidFrontmatterFields,
    ResourceLimit,
    ShadowedDuplicate,
}

impl ResourceDiagnosticCode {
    pub const fn message(self) -> &'static str {
        match self {
            Self::SourceUnavailable => "configured source is unavailable or unsupported",
            Self::SourceEnumerationDenied => "configured source could not be safely enumerated",
            Self::MetadataUnavailable => "resource metadata file could not be safely read",
            Self::MissingFrontmatter => "Markdown requires a bounded YAML frontmatter block",
            Self::FrontmatterTooLarge => "YAML frontmatter exceeds the configured metadata limit",
            Self::InvalidFrontmatterUtf8 => "YAML frontmatter must be valid UTF-8",
            Self::MalformedFrontmatter => "YAML frontmatter could not be parsed",
            Self::InvalidFrontmatterFields => {
                "frontmatter requires a valid name and short, single-line description"
            }
            Self::ResourceLimit => "source exceeds the bounded resource discovery limit",
            Self::ShadowedDuplicate => "resource is shadowed by a higher-priority source",
        }
    }
}

/// Diagnostics contain source IDs and source-relative paths only; they never include raw file
/// contents, absolute roots, OS error strings, or parser error snippets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ResourceDiagnostic {
    pub source_id: String,
    pub relative_path: Option<String>,
    pub code: ResourceDiagnosticCode,
    pub shadowed_by: Option<String>,
}

impl ResourceDiagnostic {
    pub fn message(&self) -> &'static str {
        self.code.message()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CatalogError {
    TooManySources,
    InvalidSourceId,
    DuplicateSourceId,
    RelativeSourceRoot,
    GenerationExhausted,
}

impl fmt::Display for CatalogError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::TooManySources => "too many resource sources",
            Self::InvalidSourceId => "invalid resource source ID",
            Self::DuplicateSourceId => "duplicate resource source ID",
            Self::RelativeSourceRoot => "resource source root must be absolute",
            Self::GenerationExhausted => "resource snapshot generation exhausted",
        })
    }
}

impl std::error::Error for CatalogError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResourceError {
    NotFound,
    WrongKind,
    Unavailable,
    StaleDiscovery,
    InvalidUtf8,
    ContentTooLarge,
    MalformedTemplate,
}

impl fmt::Display for ResourceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NotFound => "resource is not present in this discovery snapshot",
            Self::WrongKind => "resource has a different kind",
            Self::Unavailable => "selected resource is unavailable or denied",
            Self::StaleDiscovery => "resource metadata changed; explicitly reload discovery",
            Self::InvalidUtf8 => "resource content must be valid UTF-8",
            Self::ContentTooLarge => "selected resource exceeds its content limit",
            Self::MalformedTemplate => "prompt template has malformed interpolation syntax",
        })
    }
}

impl std::error::Error for ResourceError {}

/// Safe template interpolation errors. Names are restricted to ASCII identifiers and no
/// template/content excerpts are included in diagnostics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TemplateError {
    Malformed,
    MissingVariable(String),
    UnusedVariable(String),
    TooManyVariables,
    VariableTooLarge,
    RenderedTooLarge,
}

impl fmt::Display for TemplateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Malformed => f.write_str("malformed prompt-template interpolation"),
            Self::MissingVariable(name) => write!(f, "missing prompt-template variable `{name}`"),
            Self::UnusedVariable(name) => write!(f, "unused prompt-template variable `{name}`"),
            Self::TooManyVariables => f.write_str("too many prompt-template variables"),
            Self::VariableTooLarge => {
                f.write_str("prompt-template variable exceeds its size limit")
            }
            Self::RenderedTooLarge => f.write_str("rendered prompt exceeds its size limit"),
        }
    }
}

impl std::error::Error for TemplateError {}

#[derive(Clone)]
pub struct ResourceCatalog {
    snapshot: Arc<CatalogSnapshot>,
    configurations: Arc<Vec<SourceConfig>>,
    policy: DiscoveryPolicy,
}

struct CatalogSnapshot {
    generation: u64,
    sources: Vec<OpenedSource>,
    by_key: BTreeMap<(ResourceKind, String), DiscoveredResource>,
    resources: Vec<ResourceMetadata>,
    diagnostics: Vec<ResourceDiagnostic>,
}

struct OpenedSource {
    workspace: Workspace,
}

#[derive(Clone)]
struct DiscoveredResource {
    metadata: ResourceMetadata,
    source_index: usize,
    relative_path: String,
    skill_directory: Option<String>,
}

impl ResourceCatalog {
    /// Discover conventional text resources beneath caller-supplied roots.
    ///
    /// Skill locations are `<user_home>/.agents/skills`,
    /// `<project_root>/.agents/skills`, and `<project_root>/.pi/skills`; the Agent Skills
    /// directory wins a same-scope duplicate over the Pi-specific directory. Prompt locations
    /// are `<user_config_root>/demi/prompts` and `<project_root>/.pi/prompts`. For a collision of
    /// the same resource kind/name, Project wins over Global; within one scope, the lexically
    /// smaller source ID wins, then the lexically smaller source-relative path. Shadowed entries
    /// are reported in [`Self::diagnostics`]. Project resources are discovered without a trust
    /// prompt. All discovered content—including user resources and metadata descriptions—remains
    /// marked untrusted. That marker is provenance, not a prompt-injection defense; resource text
    /// can influence an agent to use native actions already authorized by its host. Missing or
    /// unreadable configured locations are safe diagnostics.
    ///
    /// Only these exact directories are inspected. The supplied roots must be absolute; no
    /// environment variables, implicit home, or current directory are consulted. This returns
    /// the existing content-only catalog: metadata is immediately available from
    /// [`Self::resources`], skill bodies load only through [`Self::select_skill`], and companion
    /// files require a later [`SelectedSkill::read_reference`] call. Templates are selected and
    /// explicitly rendered through [`Self::select_prompt_template`] and
    /// [`SelectedPromptTemplate::render`]; rendering does not submit user input.
    pub fn discover(roots: DiscoveryRoots) -> Result<Self, CatalogError> {
        let mut sources = Vec::new();
        if let Some(home) = roots.user_home {
            sources.push(SourceConfig::new(
                "user-agent-skills",
                ResourceKind::Skill,
                ResourceScope::Global,
                SourceTrust::Trusted,
                home.join(".agents/skills"),
            ));
        }
        if let Some(config) = roots.user_config_root {
            sources.push(SourceConfig::new(
                "user-prompts",
                ResourceKind::PromptTemplate,
                ResourceScope::Global,
                SourceTrust::Trusted,
                config.join("demi/prompts"),
            ));
        }
        if let Some(project) = roots.project_root {
            sources.push(SourceConfig::new(
                "project-agent-skills",
                ResourceKind::Skill,
                ResourceScope::Project,
                SourceTrust::Untrusted,
                project.join(".agents/skills"),
            ));
            sources.push(SourceConfig::new(
                "project-pi-skills",
                ResourceKind::Skill,
                ResourceScope::Project,
                SourceTrust::Untrusted,
                project.join(".pi/skills"),
            ));
            sources.push(SourceConfig::new(
                "project-prompts",
                ResourceKind::PromptTemplate,
                ResourceScope::Project,
                SourceTrust::Untrusted,
                project.join(".pi/prompts"),
            ));
        }
        // Project text is discovered automatically; its Untrusted provenance is not a prompt
        // or a capability decision. The existing catalog always keeps resource text untrusted.
        Self::load(sources, DiscoveryPolicy::include_untrusted())
    }

    /// Build an immutable discovery manifest from explicitly configured source roots only.
    /// Bad/unavailable sources and files produce per-source diagnostics without suppressing
    /// healthy sources. Invalid global configuration is rejected as a whole.
    pub fn load(
        mut sources: Vec<SourceConfig>,
        policy: DiscoveryPolicy,
    ) -> Result<Self, CatalogError> {
        validate_sources(&sources)?;
        sources.sort_by(source_order);
        let generation = next_generation()?;
        let mut opened_sources = Vec::new();
        let mut candidates = Vec::new();
        let mut diagnostics = Vec::new();
        let mut metadata_files = 0;

        'sources: for config in &sources {
            if !config.enabled
                || (!policy.include_untrusted_sources && config.trust == SourceTrust::Untrusted)
            {
                continue;
            }
            let workspace = match Workspace::open(&config.root) {
                Ok(workspace) => workspace,
                Err(_) => {
                    diagnostics.push(ResourceDiagnostic {
                        source_id: config.id.clone(),
                        relative_path: None,
                        code: ResourceDiagnosticCode::SourceUnavailable,
                        shadowed_by: None,
                    });
                    continue;
                }
            };
            let source_index = opened_sources.len();
            opened_sources.push(OpenedSource { workspace });
            let entries = match opened_sources[source_index]
                .workspace
                .list("", MAX_SOURCE_ENTRIES)
            {
                Ok(entries) => entries,
                Err(_) => {
                    diagnostics.push(ResourceDiagnostic {
                        source_id: config.id.clone(),
                        relative_path: None,
                        code: ResourceDiagnosticCode::SourceEnumerationDenied,
                        shadowed_by: None,
                    });
                    continue;
                }
            };

            for entry in entries {
                let relative_path = match config.kind {
                    ResourceKind::Skill if entry.directory => {
                        format!("{}/SKILL.md", entry.name)
                    }
                    ResourceKind::PromptTemplate
                        if !entry.directory && entry.name.ends_with(".md") =>
                    {
                        entry.name.clone()
                    }
                    _ => continue,
                };
                if !permits_unprotected_path(&relative_path) {
                    continue;
                }
                if metadata_files == MAX_METADATA_FILES {
                    diagnostics.push(ResourceDiagnostic {
                        source_id: config.id.clone(),
                        relative_path: None,
                        code: ResourceDiagnosticCode::ResourceLimit,
                        shadowed_by: None,
                    });
                    break 'sources;
                }
                metadata_files += 1;
                let prefix = match opened_sources[source_index]
                    .workspace
                    .read_prefix(&relative_path, FRONTMATTER_LIMIT_BYTES)
                {
                    Ok(prefix) => prefix,
                    Err(_) => {
                        diagnostics.push(ResourceDiagnostic {
                            source_id: config.id.clone(),
                            relative_path: Some(relative_path),
                            code: ResourceDiagnosticCode::MetadataUnavailable,
                            shadowed_by: None,
                        });
                        continue;
                    }
                };
                let parsed = match frontmatter::parse(&prefix.bytes, prefix.truncated) {
                    Ok(parsed) => parsed,
                    Err(error) => {
                        diagnostics.push(ResourceDiagnostic {
                            source_id: config.id.clone(),
                            relative_path: Some(relative_path),
                            code: error.diagnostic_code(),
                            shadowed_by: None,
                        });
                        continue;
                    }
                };
                let provenance = provenance_for(
                    config,
                    relative_path.clone(),
                    parsed.name.clone(),
                    generation,
                );
                let metadata = ResourceMetadata {
                    kind: config.kind,
                    name: parsed.name,
                    description: parsed.description,
                    provenance,
                    untrusted: true,
                };
                candidates.push(DiscoveredResource {
                    metadata,
                    source_index,
                    relative_path,
                    skill_directory: (config.kind == ResourceKind::Skill)
                        .then(|| entry.name.clone()),
                });
            }
        }

        candidates.sort_by(discovered_order);
        let mut by_key: BTreeMap<(ResourceKind, String), DiscoveredResource> = BTreeMap::new();
        for candidate in candidates {
            let key = (candidate.metadata.kind, candidate.metadata.name.clone());
            if let Some(winner) = by_key.get(&key) {
                diagnostics.push(ResourceDiagnostic {
                    source_id: candidate.metadata.provenance.source_id.clone(),
                    relative_path: Some(candidate.relative_path),
                    code: ResourceDiagnosticCode::ShadowedDuplicate,
                    shadowed_by: Some(winner.metadata.provenance.source_id.clone()),
                });
            } else {
                by_key.insert(key, candidate);
            }
        }
        diagnostics.sort_by(|left, right| {
            left.source_id
                .cmp(&right.source_id)
                .then(left.relative_path.cmp(&right.relative_path))
                .then(left.code.cmp(&right.code))
        });
        let resources = by_key.values().map(|item| item.metadata.clone()).collect();
        Ok(Self {
            snapshot: Arc::new(CatalogSnapshot {
                generation,
                sources: opened_sources,
                by_key,
                resources,
                diagnostics,
            }),
            configurations: Arc::new(sources),
            policy,
        })
    }

    /// Reopen configured roots and create a new immutable discovery manifest. The previous
    /// catalog and already selected content remain usable; source changes are not observed by
    /// either manifest's discovery list until a caller explicitly reloads/reconfigures.
    pub fn reload(&self) -> Result<Self, CatalogError> {
        Self::load((*self.configurations).clone(), self.policy)
    }

    /// Build a replacement catalog with caller-supplied source enablement/trust decisions.
    pub fn reconfigure(
        &self,
        sources: Vec<SourceConfig>,
        policy: DiscoveryPolicy,
    ) -> Result<Self, CatalogError> {
        Self::load(sources, policy)
    }

    pub fn generation(&self) -> u64 {
        self.snapshot.generation
    }

    /// Discovery metadata only; no instruction or prompt body is included.
    pub fn resources(&self) -> &[ResourceMetadata] {
        &self.snapshot.resources
    }

    pub fn diagnostics(&self) -> &[ResourceDiagnostic] {
        &self.snapshot.diagnostics
    }

    /// Explicitly load one discovered skill's instructions. No referenced file is opened until
    /// `SelectedSkill::read_reference` is separately called.
    pub fn select_skill(&self, name: &str) -> Result<SelectedSkill, ResourceError> {
        let resource = self.find(name, ResourceKind::Skill)?;
        let source = &self.snapshot.sources[resource.source_index];
        let bytes = read_limited(
            &source.workspace,
            &resource.relative_path,
            MAX_SKILL_CONTENT_BYTES,
        )?;
        let (metadata, body) = selected_body(&bytes)?;
        if metadata.name != resource.metadata.name
            || metadata.description != resource.metadata.description
        {
            return Err(ResourceError::StaleDiscovery);
        }
        let mut provenance = resource.metadata.provenance.clone();
        provenance.relative_path = resource.relative_path.clone();
        Ok(SelectedSkill {
            metadata: resource.metadata.clone(),
            instructions: UntrustedContent::new(body.to_owned(), provenance),
            snapshot: self.snapshot.clone(),
            source_index: resource.source_index,
            skill_directory: resource
                .skill_directory
                .clone()
                .ok_or(ResourceError::Unavailable)?,
        })
    }

    /// Explicitly load one prompt template. Its body is validated as a literal placeholder
    /// template; interpolation occurs only when the caller supplies a typed string map.
    pub fn select_prompt_template(
        &self,
        name: &str,
    ) -> Result<SelectedPromptTemplate, ResourceError> {
        let resource = self.find(name, ResourceKind::PromptTemplate)?;
        let source = &self.snapshot.sources[resource.source_index];
        let bytes = read_limited(
            &source.workspace,
            &resource.relative_path,
            MAX_PROMPT_TEMPLATE_BYTES + FRONTMATTER_LIMIT_BYTES,
        )?;
        let (metadata, body) = selected_body(&bytes)?;
        if metadata.name != resource.metadata.name
            || metadata.description != resource.metadata.description
        {
            return Err(ResourceError::StaleDiscovery);
        }
        if body.len() > MAX_PROMPT_TEMPLATE_BYTES {
            return Err(ResourceError::ContentTooLarge);
        }
        template::validate_template(body).map_err(|_| ResourceError::MalformedTemplate)?;
        let provenance = resource.metadata.provenance.clone();
        Ok(SelectedPromptTemplate {
            metadata: resource.metadata.clone(),
            template: UntrustedContent::new(body.to_owned(), provenance),
        })
    }

    fn find(&self, name: &str, kind: ResourceKind) -> Result<&DiscoveredResource, ResourceError> {
        if let Some(resource) = self.snapshot.by_key.get(&(kind, name.to_owned())) {
            return Ok(resource);
        }
        if self
            .snapshot
            .by_key
            .keys()
            .any(|(found_kind, found_name)| found_name == name && *found_kind != kind)
        {
            Err(ResourceError::WrongKind)
        } else {
            Err(ResourceError::NotFound)
        }
    }
}

/// Explicitly selected skill instructions and capability to read one relative supporting file
/// at a time. No directory scan or companion-file load occurs during selection.
pub struct SelectedSkill {
    metadata: ResourceMetadata,
    instructions: UntrustedContent,
    snapshot: Arc<CatalogSnapshot>,
    source_index: usize,
    skill_directory: String,
}

impl SelectedSkill {
    pub fn metadata(&self) -> &ResourceMetadata {
        &self.metadata
    }

    pub fn instructions(&self) -> &UntrustedContent {
        &self.instructions
    }

    /// Load a file relative to this skill directory. The shared confined Workspace rejects
    /// absolute/traversal paths, symlinks, hard links, special files, and escapes at use time.
    /// The shared built-in read policy also denies protected/hidden path components.
    pub fn read_reference(&self, relative: &str) -> Result<UntrustedContent, ResourceError> {
        let path = format!("{}/{}", self.skill_directory, relative);
        let source = self
            .snapshot
            .sources
            .get(self.source_index)
            .ok_or(ResourceError::Unavailable)?;
        let bytes = read_limited(&source.workspace, &path, MAX_SKILL_CONTENT_BYTES)?;
        let text = String::from_utf8(bytes).map_err(|_| ResourceError::InvalidUtf8)?;
        let mut provenance = self.instructions.provenance.clone();
        provenance.relative_path = path;
        Ok(UntrustedContent::new(text, provenance))
    }
}

/// Explicitly selected Markdown prompt template, separate from a skill and executable tool.
pub struct SelectedPromptTemplate {
    metadata: ResourceMetadata,
    template: UntrustedContent,
}

impl SelectedPromptTemplate {
    pub fn metadata(&self) -> &ResourceMetadata {
        &self.metadata
    }

    pub fn template(&self) -> &UntrustedContent {
        &self.template
    }

    /// Substitute `{{identifier}}` values literally and exactly once. This is not shell,
    /// Markdown, or expression evaluation; the rendered result remains explicitly untrusted.
    pub fn render(
        &self,
        variables: &BTreeMap<String, String>,
    ) -> Result<UntrustedContent, TemplateError> {
        template::render(
            self.template.text(),
            variables,
            self.template.provenance.clone(),
        )
    }
}

fn validate_sources(sources: &[SourceConfig]) -> Result<(), CatalogError> {
    if sources.len() > MAX_SOURCES {
        return Err(CatalogError::TooManySources);
    }
    let mut ids = BTreeSet::new();
    for source in sources {
        if !valid_source_id(&source.id) {
            return Err(CatalogError::InvalidSourceId);
        }
        if !ids.insert(source.id.as_str()) {
            return Err(CatalogError::DuplicateSourceId);
        }
        if !source.root.is_absolute() {
            return Err(CatalogError::RelativeSourceRoot);
        }
    }
    Ok(())
}

fn valid_source_id(id: &str) -> bool {
    id.len() <= 64
        && !id.is_empty()
        && id.bytes().enumerate().all(|(index, byte)| {
            if index == 0 {
                byte.is_ascii_alphanumeric()
            } else {
                byte.is_ascii_alphanumeric() || b"._-".contains(&byte)
            }
        })
}

fn source_order(left: &SourceConfig, right: &SourceConfig) -> Ordering {
    right.scope.cmp(&left.scope).then(left.id.cmp(&right.id))
}

fn discovered_order(left: &DiscoveredResource, right: &DiscoveredResource) -> Ordering {
    left.metadata
        .kind
        .cmp(&right.metadata.kind)
        .then(left.metadata.name.cmp(&right.metadata.name))
        // Project always outranks global. Within one scope the stable source ID wins,
        // followed by a stable root-relative path for duplicates within that source.
        .then(
            right
                .metadata
                .provenance
                .scope
                .cmp(&left.metadata.provenance.scope),
        )
        .then(
            left.metadata
                .provenance
                .source_id
                .cmp(&right.metadata.provenance.source_id),
        )
        .then(left.relative_path.cmp(&right.relative_path))
}

fn provenance_for(
    source: &SourceConfig,
    relative_path: String,
    resource_name: String,
    generation: u64,
) -> ResourceProvenance {
    ResourceProvenance::new(
        source.id.clone(),
        source.kind,
        source.scope,
        source.trust,
        relative_path,
        resource_name,
        generation,
    )
}

fn next_generation() -> Result<u64, CatalogError> {
    NEXT_GENERATION
        .fetch_update(
            AtomicOrdering::Relaxed,
            AtomicOrdering::Relaxed,
            |current| current.checked_add(1),
        )
        .map_err(|_| CatalogError::GenerationExhausted)
}

fn read_limited(
    workspace: &Workspace,
    path: &str,
    max_bytes: usize,
) -> Result<Vec<u8>, ResourceError> {
    if !permits_unprotected_path(path) {
        return Err(ResourceError::Unavailable);
    }
    if max_bytes > demi_workspace::MAX_READ_BYTES {
        return Err(ResourceError::ContentTooLarge);
    }
    workspace.read(path, max_bytes).map_err(|_| {
        if workspace
            .read_prefix(path, max_bytes)
            .is_ok_and(|prefix| prefix.truncated)
        {
            ResourceError::ContentTooLarge
        } else {
            ResourceError::Unavailable
        }
    })
}

fn selected_body(bytes: &[u8]) -> Result<(frontmatter::Metadata, &str), ResourceError> {
    let metadata = frontmatter::parse(bytes, false).map_err(|error| match error {
        frontmatter::MetadataError::InvalidUtf8 => ResourceError::InvalidUtf8,
        frontmatter::MetadataError::HeaderTooLarge => ResourceError::ContentTooLarge,
        _ => ResourceError::Unavailable,
    })?;
    let body = std::str::from_utf8(&bytes[metadata.body_offset..])
        .map_err(|_| ResourceError::InvalidUtf8)?;
    Ok((metadata, body))
}

#[cfg(all(test, target_os = "linux"))]
mod tests;
