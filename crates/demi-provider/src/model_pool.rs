//! Host-owned, credential-free snapshots and session-only model routing.
//!
//! The built-in pool is an explicit configuration allowlist filtered by adapters Demi can use.
//! It is not a remote catalog. OpenAI Chat Completions and ChatGPT subscription Responses
//! accept configured model IDs (not verified entitlements), reject explicit thinking controls,
//! and have no bundled context-window catalog. Any
//! `context_window` in user configuration is therefore user-supplied metadata, not a verified
//! provider claim. Unknown ID-derived tiers remain an explicitly heuristic `None`.
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    fmt,
    sync::{Arc, Mutex},
};

use demi_core::ProviderSelection;
use serde::Deserialize;

const MAX_CONFIG_BYTES: usize = 64 * 1024;
const MAX_CONFIG_MODELS: usize = 256;
const MAX_ALIASES_PER_MODEL: usize = 32;
const MAX_REFERENCE_BYTES: usize = 256;
const MAX_OPENAI_MODEL_ID_BYTES: usize = 128;
pub const MAX_PINNED_ASSIGNMENTS: usize = 4096;

/// Configuration has no credential fields. Provider credentials remain in provider-specific
/// runtime configuration and are never copied into snapshots, selections, or router state.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelPoolConfig {
    version: u32,
    models: Vec<ConfiguredModel>,
    default: String,
    cheap: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfiguredModel {
    /// Canonical `provider/model-id` identity.
    model: String,
    #[serde(default)]
    aliases: Vec<String>,
    /// User-supplied context-window metadata; not remotely verified by this module.
    #[serde(default)]
    context_window: Option<u32>,
}

impl ModelPoolConfig {
    /// Parse and validate the bounded JSON configuration format (version 1).
    pub fn from_json(bytes: &[u8]) -> Result<Self, ModelPoolError> {
        if bytes.len() > MAX_CONFIG_BYTES {
            return Err(ModelPoolError::InvalidConfiguration(
                "configuration exceeds the 64 KiB limit".into(),
            ));
        }
        let config: Self = serde_json::from_slice(bytes).map_err(|_| {
            ModelPoolError::InvalidConfiguration(
                "configuration is not valid model-pool JSON".into(),
            )
        })?;
        config.validate()?;
        Ok(config)
    }

    fn validate(&self) -> Result<(), ModelPoolError> {
        if self.version != 1 {
            return Err(ModelPoolError::InvalidConfiguration(
                "unsupported configuration version (expected 1)".into(),
            ));
        }
        if self.models.is_empty() || self.models.len() > MAX_CONFIG_MODELS {
            return Err(ModelPoolError::InvalidConfiguration(format!(
                "models must contain between 1 and {MAX_CONFIG_MODELS} entries"
            )));
        }
        validate_reference(&self.default)?;
        validate_reference(&self.cheap)?;

        let mut canonical_ids = HashSet::new();
        for model in &self.models {
            let (provider, id) = parse_canonical(&model.model).ok_or_else(|| {
                ModelPoolError::InvalidConfiguration(format!(
                    "model identity {:?} must be canonical provider/model-id",
                    model.model
                ))
            })?;
            if !canonical_ids.insert(normalized_canonical(provider, id).to_ascii_lowercase()) {
                return Err(ModelPoolError::InvalidConfiguration(format!(
                    "duplicate model identity {:?}",
                    model.model
                )));
            }
            if (provider.eq_ignore_ascii_case("openai")
                || provider.eq_ignore_ascii_case("openai-codex"))
                && id.len() > MAX_OPENAI_MODEL_ID_BYTES
            {
                return Err(ModelPoolError::InvalidConfiguration(format!(
                    "OpenAI model identity {:?} exceeds the adapter's {MAX_OPENAI_MODEL_ID_BYTES}-byte model ID limit",
                    model.model
                )));
            }
            if model.context_window == Some(0) {
                return Err(ModelPoolError::InvalidConfiguration(format!(
                    "model {:?} has an invalid zero context_window",
                    model.model
                )));
            }
            if model.aliases.len() > MAX_ALIASES_PER_MODEL {
                return Err(ModelPoolError::InvalidConfiguration(format!(
                    "model {:?} has more than {MAX_ALIASES_PER_MODEL} aliases",
                    model.model
                )));
            }
            for alias in &model.aliases {
                validate_reference(alias).map_err(|_| {
                    ModelPoolError::InvalidConfiguration(format!(
                        "model {:?} has an invalid alias",
                        model.model
                    ))
                })?;
            }
        }
        Ok(())
    }

    /// Build a router from configured model identities and currently usable adapters.
    /// OpenAI API-key and Codex subscription routes are distinct explicit adapters. Their
    /// thinking lists are empty: explicit thinking constraints fail rather than disappearing.
    pub fn build_router(
        &self,
        availability: ProviderAvailability,
    ) -> Result<SessionModelRouter, ModelPoolError> {
        let descriptors = self
            .models
            .iter()
            .filter_map(|entry| {
                let (provider, _) = parse_canonical(&entry.model)?;
                // This is the complete currently shipped production adapter set. Scripted is
                // intentionally not a model-pool provider and remains the CLI's zero-network
                // default, independent of the user's configured live-provider pool.
                if !(provider.eq_ignore_ascii_case("openai") && availability.openai
                    || provider.eq_ignore_ascii_case("openai-codex") && availability.codex)
                {
                    return None;
                }
                Some(EligibleModelDescriptor {
                    canonical_id: entry.model.clone(),
                    aliases: entry.aliases.clone(),
                    context_window: entry.context_window,
                    thinking_levels: Vec::new(),
                })
            })
            .collect();
        let registry = Arc::new(ModelRegistrySnapshot::from_eligible(descriptors)?);
        let default = registry.resolve(&ModelRequest::new(Some(self.default.clone())))?;
        let cheap = registry.resolve(&ModelRequest::new(Some(self.cheap.clone())))?;
        SessionModelRouter::new(registry, default, cheap)
    }
}

/// Availability is runtime state, kept out of persisted configuration. Tests can provide a
/// deterministic fake availability snapshot without reading credentials or contacting providers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProviderAvailability {
    pub openai: bool,
    /// Configured subscription route is eligible even before login. Not an entitlement claim.
    pub codex: bool,
}

/// A host/adapter-verified eligible model record used to create an immutable snapshot.
/// `context_window` is optional because unknown metadata must not be guessed. Capabilities must
/// reflect actual adapter wire support; caller-provided capability claims are trusted host input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EligibleModelDescriptor {
    pub canonical_id: String,
    pub aliases: Vec<String>,
    pub context_window: Option<u32>,
    pub thinking_levels: Vec<ThinkingLevel>,
}

/// Thinking levels exposed by an adapter. The built-in OpenAI and Codex adapters expose none
/// because the frozen provider request cannot carry a thinking-control parameter.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ThinkingLevel {
    Off,
    Minimal,
    Low,
    Medium,
    High,
    Xhigh,
    Max,
}

impl ThinkingLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Minimal => "minimal",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Xhigh => "xhigh",
            Self::Max => "max",
        }
    }
}

impl fmt::Display for ThinkingLevel {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Constraints for a model identity request. A requested identity is resolved once; constraints
/// reject that identity rather than silently substituting another model.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ModelRequest {
    pub model: Option<String>,
    pub thinking: Option<ThinkingLevel>,
    pub minimum_context_window: Option<u32>,
}

impl ModelRequest {
    pub fn new(model: Option<String>) -> Self {
        Self {
            model,
            ..Self::default()
        }
    }

    pub fn with_thinking(mut self, thinking: ThinkingLevel) -> Self {
        self.thinking = Some(thinking);
        self
    }

    pub fn with_minimum_context_window(mut self, minimum: u32) -> Self {
        self.minimum_context_window = Some(minimum);
        self
    }
}

/// One eligible model, including only public identity and explicit metadata.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EligibleModel {
    canonical_id: String,
    provider: String,
    model_id: String,
    aliases: Vec<String>,
    context_window: Option<u32>,
    thinking_levels: Vec<ThinkingLevel>,
}

impl EligibleModel {
    pub fn canonical_id(&self) -> &str {
        &self.canonical_id
    }

    pub fn provider(&self) -> &str {
        &self.provider
    }

    pub fn model_id(&self) -> &str {
        &self.model_id
    }

    pub fn aliases(&self) -> &[String] {
        &self.aliases
    }

    /// User-supplied or adapter-verified metadata, if known. The built-in adapter does not
    /// populate this from a remote catalog.
    pub fn context_window(&self) -> Option<u32> {
        self.context_window
    }

    pub fn thinking_levels(&self) -> &[ThinkingLevel] {
        &self.thinking_levels
    }
}

/// Immutable, deterministic snapshot of genuinely eligible models.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ModelRegistrySnapshot {
    models: Vec<EligibleModel>,
}

impl ModelRegistrySnapshot {
    /// The caller must pass only models from supported adapters with usable explicit
    /// configuration. This constructor does not discover models or contact a catalog.
    pub fn from_eligible(
        descriptors: Vec<EligibleModelDescriptor>,
    ) -> Result<Self, ModelPoolError> {
        if descriptors.len() > MAX_CONFIG_MODELS {
            return Err(ModelPoolError::InvalidConfiguration(format!(
                "eligible model snapshot exceeds {MAX_CONFIG_MODELS} entries"
            )));
        }
        let mut canonical_ids = HashSet::new();
        let mut models = Vec::with_capacity(descriptors.len());
        for descriptor in descriptors {
            let (provider, model_id) =
                parse_canonical(&descriptor.canonical_id).ok_or_else(|| {
                    ModelPoolError::InvalidConfiguration(format!(
                        "eligible model identity {:?} is not canonical provider/model-id",
                        descriptor.canonical_id
                    ))
                })?;
            let canonical_id = normalized_canonical(provider, model_id);
            let provider = provider.to_ascii_lowercase();
            if !canonical_ids.insert(canonical_id.to_ascii_lowercase()) {
                return Err(ModelPoolError::InvalidConfiguration(format!(
                    "duplicate eligible model identity {canonical_id:?}"
                )));
            }
            if (provider.eq_ignore_ascii_case("openai")
                || provider.eq_ignore_ascii_case("openai-codex"))
                && model_id.len() > MAX_OPENAI_MODEL_ID_BYTES
            {
                return Err(ModelPoolError::InvalidConfiguration(format!(
                    "eligible OpenAI model {canonical_id:?} exceeds the adapter's {MAX_OPENAI_MODEL_ID_BYTES}-byte model ID limit"
                )));
            }
            if descriptor.context_window == Some(0) {
                return Err(ModelPoolError::InvalidConfiguration(format!(
                    "eligible model {canonical_id:?} has an invalid zero context window"
                )));
            }
            if descriptor.aliases.len() > MAX_ALIASES_PER_MODEL {
                return Err(ModelPoolError::InvalidConfiguration(format!(
                    "eligible model {canonical_id:?} has too many aliases"
                )));
            }
            for alias in &descriptor.aliases {
                validate_reference(alias).map_err(|_| {
                    ModelPoolError::InvalidConfiguration(format!(
                        "eligible model {canonical_id:?} has an invalid alias"
                    ))
                })?;
            }
            let mut thinking_levels = descriptor.thinking_levels;
            thinking_levels.sort_by_key(|level| level.as_str());
            thinking_levels.dedup();
            models.push(EligibleModel {
                canonical_id,
                provider,
                model_id: model_id.to_owned(),
                aliases: descriptor.aliases,
                context_window: descriptor.context_window,
                thinking_levels,
            });
        }
        models.sort_by(|left, right| left.canonical_id.cmp(&right.canonical_id));
        Ok(Self { models })
    }

    pub fn models(&self) -> &[EligibleModel] {
        &self.models
    }

    /// Resolve a requested canonical ID, adapter model ID, explicit alias, or fuzzy identity.
    /// Ties are errors (sorted canonically), never selected by registry enumeration order.
    pub fn resolve(&self, request: &ModelRequest) -> Result<ModelSelection, ModelPoolError> {
        let reference = request
            .model
            .as_deref()
            .ok_or(ModelPoolError::MissingModelReference)?;
        validate_reference(reference)?;
        validate_constraints(request)?;
        let model = self.resolve_identity(reference)?;
        selection_with_constraints(model, request)
    }

    /// Validate a persisted canonical identity, never interpreting it as an alias,
    /// short model ID, or fuzzy request. Missing pins must remain unavailable.
    pub fn resolve_exact(&self, request: &ModelRequest) -> Result<ModelSelection, ModelPoolError> {
        let reference = request
            .model
            .as_deref()
            .ok_or(ModelPoolError::MissingModelReference)?;
        validate_constraints(request)?;
        let model = self
            .models
            .iter()
            .find(|model| model.canonical_id == reference)
            .ok_or_else(|| ModelPoolError::UnknownModel(reference.to_owned()))?;
        selection_with_constraints(model, request)
    }

    fn resolve_identity(&self, reference: &str) -> Result<&EligibleModel, ModelPoolError> {
        let query = normalize(reference);
        let canonical = self
            .models
            .iter()
            .filter(|model| normalize(&model.canonical_id) == query)
            .collect::<Vec<_>>();
        if !canonical.is_empty() {
            return one_match(reference, canonical);
        }

        let model_ids = self
            .models
            .iter()
            .filter(|model| normalize(&model.model_id) == query)
            .collect::<Vec<_>>();
        if !model_ids.is_empty() {
            return one_match(reference, model_ids);
        }

        let aliases = self
            .models
            .iter()
            .filter(|model| model.aliases.iter().any(|alias| normalize(alias) == query))
            .collect::<Vec<_>>();
        if !aliases.is_empty() {
            return one_match(reference, aliases);
        }

        let mut scored = self
            .models
            .iter()
            .filter_map(|model| fuzzy_model_score(reference, model).map(|score| (score, model)))
            .collect::<Vec<_>>();
        let Some(best_score) = scored.iter().map(|(score, _)| *score).min() else {
            return Err(ModelPoolError::UnknownModel(reference.to_owned()));
        };
        scored.retain(|(score, _)| *score == best_score);
        let matches = scored.into_iter().map(|(_, model)| model).collect();
        one_match(reference, matches)
    }

    fn model_by_canonical(&self, canonical_id: &str) -> Option<&EligibleModel> {
        self.models
            .iter()
            .find(|model| normalize(&model.canonical_id) == normalize(canonical_id))
    }

    fn apply_to_selection(
        &self,
        selection: &ModelSelection,
        request: &ModelRequest,
    ) -> Result<ModelSelection, ModelPoolError> {
        validate_constraints(request)?;
        let model = self
            .model_by_canonical(&selection.canonical_id)
            .ok_or_else(|| ModelPoolError::UnknownModel(selection.canonical_id.clone()))?;
        if let Some(reference) = &request.model {
            let resolved = self.resolve_identity(reference)?;
            if resolved.canonical_id != model.canonical_id {
                return Err(ModelPoolError::PinnedSelectionConflict {
                    assignment: "foreground selection".into(),
                    pinned: selection.canonical_id.clone(),
                    requested: resolved.canonical_id.clone(),
                });
            }
        }
        if let Some(selected_thinking) = selection.thinking
            && !model.thinking_levels.contains(&selected_thinking)
        {
            return Err(ModelPoolError::UnsupportedThinking {
                model: model.canonical_id.clone(),
                requested: selected_thinking,
            });
        }
        if let Some(requested_thinking) = request.thinking
            && !model.thinking_levels.contains(&requested_thinking)
        {
            return Err(ModelPoolError::UnsupportedThinking {
                model: model.canonical_id.clone(),
                requested: requested_thinking,
            });
        }
        check_context_window(model, request.minimum_context_window)?;
        Ok(ModelSelection {
            canonical_id: model.canonical_id.clone(),
            thinking: request.thinking.or(selection.thinking),
        })
    }
}

/// Fully resolved, immutable model identity and per-request thinking selection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelSelection {
    canonical_id: String,
    thinking: Option<ThinkingLevel>,
}

impl ModelSelection {
    pub fn canonical_id(&self) -> &str {
        &self.canonical_id
    }

    pub fn thinking(&self) -> Option<ThinkingLevel> {
        self.thinking
    }

    pub fn provider(&self) -> &str {
        self.canonical_id
            .split_once('/')
            .map(|(provider, _)| provider)
            .expect("validated canonical model identity")
    }

    pub fn model_id(&self) -> &str {
        self.canonical_id
            .split_once('/')
            .map(|(_, model)| model)
            .expect("validated canonical model identity")
    }

    /// Adapt the host-neutral resolved identity to Demi's existing provider selection contract.
    pub fn provider_selection(&self) -> Result<ProviderSelection, ModelPoolError> {
        if let Some(thinking) = self.thinking {
            return Err(ModelPoolError::CoreSelectionCannotCarryThinking {
                model: self.canonical_id.clone(),
                requested: thinking,
            });
        }
        Ok(ProviderSelection {
            provider: self.provider().to_owned(),
            model: self.model_id().to_owned(),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelPreset {
    Default,
    Cheap,
}

impl fmt::Display for ModelPreset {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Default => "default",
            Self::Cheap => "cheap",
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelSessionSnapshot {
    pub models: Vec<ModelSummary>,
    pub saved_default: ModelSelection,
    pub saved_cheap: ModelSelection,
    pub effective_default: ModelSelection,
    pub effective_cheap: ModelSelection,
    pub default_overridden: bool,
    pub cheap_overridden: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelSummary {
    pub canonical_id: String,
    pub aliases: Vec<String>,
    pub context_window: Option<u32>,
    pub thinking_levels: Vec<ThinkingLevel>,
}

impl From<&EligibleModel> for ModelSummary {
    fn from(model: &EligibleModel) -> Self {
        Self {
            canonical_id: model.canonical_id.clone(),
            aliases: model.aliases.clone(),
            context_window: model.context_window,
            thinking_levels: model.thinking_levels.clone(),
        }
    }
}

#[derive(Default)]
struct SessionState {
    default_override: Option<ModelSelection>,
    cheap_override: Option<ModelSelection>,
    pins: HashMap<String, ModelSelection>,
}

struct RouterInner {
    registry: Arc<ModelRegistrySnapshot>,
    saved_default: ModelSelection,
    saved_cheap: ModelSelection,
    state: Mutex<SessionState>,
}

/// Thread-safe in-process session router. Overrides and assignment pins are never persisted;
/// constructing a new router from config resets both. Changing a preset affects only later
/// unpinned assignments and subsequent foreground selections.
#[derive(Clone)]
pub struct SessionModelRouter {
    inner: Arc<RouterInner>,
}

impl SessionModelRouter {
    pub fn new(
        registry: Arc<ModelRegistrySnapshot>,
        default: ModelSelection,
        cheap: ModelSelection,
    ) -> Result<Self, ModelPoolError> {
        if default.canonical_id == cheap.canonical_id {
            return Err(ModelPoolError::PresetsMustDiffer);
        }
        let default = registry.apply_to_selection(&default, &ModelRequest::default())?;
        let cheap = registry.apply_to_selection(&cheap, &ModelRequest::default())?;
        Ok(Self {
            inner: Arc::new(RouterInner {
                registry,
                saved_default: default,
                saved_cheap: cheap,
                state: Mutex::new(SessionState::default()),
            }),
        })
    }

    pub fn registry(&self) -> Arc<ModelRegistrySnapshot> {
        Arc::clone(&self.inner.registry)
    }

    pub fn snapshot(&self) -> ModelSessionSnapshot {
        let state = self.lock_state();
        let effective_default = state
            .default_override
            .clone()
            .unwrap_or_else(|| self.inner.saved_default.clone());
        let effective_cheap = state
            .cheap_override
            .clone()
            .unwrap_or_else(|| self.inner.saved_cheap.clone());
        ModelSessionSnapshot {
            models: self
                .inner
                .registry
                .models()
                .iter()
                .map(ModelSummary::from)
                .collect(),
            saved_default: self.inner.saved_default.clone(),
            saved_cheap: self.inner.saved_cheap.clone(),
            effective_default,
            effective_cheap,
            default_overridden: state.default_override.is_some(),
            cheap_overridden: state.cheap_override.is_some(),
        }
    }

    /// Change one session preset without writing any configuration. The two effective presets
    /// must remain distinct named choices.
    pub fn set_session_override(
        &self,
        preset: ModelPreset,
        reference: &str,
    ) -> Result<ModelSelection, ModelPoolError> {
        let selection = self
            .inner
            .registry
            .resolve(&ModelRequest::new(Some(reference.to_owned())))?;
        let mut state = self.lock_state();
        let other = match preset {
            ModelPreset::Default => state
                .cheap_override
                .as_ref()
                .unwrap_or(&self.inner.saved_cheap),
            ModelPreset::Cheap => state
                .default_override
                .as_ref()
                .unwrap_or(&self.inner.saved_default),
        };
        if selection.canonical_id == other.canonical_id {
            return Err(ModelPoolError::DuplicateSessionPreset {
                preset,
                model: selection.canonical_id,
            });
        }
        match preset {
            ModelPreset::Default => state.default_override = Some(selection.clone()),
            ModelPreset::Cheap => state.cheap_override = Some(selection.clone()),
        }
        Ok(selection)
    }

    pub fn clear_session_override(&self, preset: ModelPreset) -> Result<(), ModelPoolError> {
        let mut state = self.lock_state();
        let default = if preset == ModelPreset::Default {
            &self.inner.saved_default
        } else {
            state
                .default_override
                .as_ref()
                .unwrap_or(&self.inner.saved_default)
        };
        let cheap = if preset == ModelPreset::Cheap {
            &self.inner.saved_cheap
        } else {
            state
                .cheap_override
                .as_ref()
                .unwrap_or(&self.inner.saved_cheap)
        };
        if default.canonical_id == cheap.canonical_id {
            return Err(ModelPoolError::DuplicateSessionPreset {
                preset,
                model: match preset {
                    ModelPreset::Default => default.canonical_id.clone(),
                    ModelPreset::Cheap => cheap.canonical_id.clone(),
                },
            });
        }
        match preset {
            ModelPreset::Default => state.default_override = None,
            ModelPreset::Cheap => state.cheap_override = None,
        }
        Ok(())
    }

    pub fn effective_preset(&self, preset: ModelPreset) -> ModelSelection {
        let state = self.lock_state();
        match preset {
            ModelPreset::Default => state
                .default_override
                .clone()
                .unwrap_or_else(|| self.inner.saved_default.clone()),
            ModelPreset::Cheap => state
                .cheap_override
                .clone()
                .unwrap_or_else(|| self.inner.saved_cheap.clone()),
        }
    }

    /// Select for a foreground turn. No assignment pin is created, so a later preset update is
    /// observed by the next foreground turn. Explicit model references never fall back.
    pub fn select_for_foreground_turn(
        &self,
        preset: ModelPreset,
        request: &ModelRequest,
    ) -> Result<ModelSelection, ModelPoolError> {
        if request.model.is_some() {
            return self.inner.registry.resolve(request);
        }
        let base = self.effective_preset(preset);
        self.inner.registry.apply_to_selection(&base, request)
    }

    /// Pin the selection for a stable worker/assignment key. Repeated calls preserve the first
    /// selected identity despite later default changes. Explicit conflicting requests fail.
    pub fn pin_assignment(
        &self,
        assignment_id: &str,
        preset: ModelPreset,
        request: &ModelRequest,
    ) -> Result<ModelSelection, ModelPoolError> {
        validate_assignment_id(assignment_id)?;
        let mut state = self.lock_state();
        if let Some(pinned) = state.pins.get(assignment_id) {
            if let Some(reference) = &request.model {
                let requested = self.inner.registry.resolve_identity(reference)?;
                if requested.canonical_id != pinned.canonical_id {
                    return Err(ModelPoolError::PinnedSelectionConflict {
                        assignment: assignment_id.to_owned(),
                        pinned: pinned.canonical_id.clone(),
                        requested: requested.canonical_id.clone(),
                    });
                }
            }
            if let Some(thinking) = request.thinking
                && pinned.thinking != Some(thinking)
            {
                return Err(ModelPoolError::PinnedThinkingConflict {
                    assignment: assignment_id.to_owned(),
                    pinned: pinned.thinking,
                    requested: thinking,
                });
            }
            let validated = self.inner.registry.apply_to_selection(pinned, request)?;
            return Ok(validated);
        }
        if state.pins.len() >= MAX_PINNED_ASSIGNMENTS {
            return Err(ModelPoolError::AssignmentLimit(MAX_PINNED_ASSIGNMENTS));
        }
        let base = state
            .preset(preset, &self.inner.saved_default, &self.inner.saved_cheap)
            .clone();
        let selection = if request.model.is_some() {
            self.inner.registry.resolve(request)?
        } else {
            self.inner.registry.apply_to_selection(&base, request)?
        };
        state
            .pins
            .insert(assignment_id.to_owned(), selection.clone());
        Ok(selection)
    }

    /// Restore a caller-persisted pin when reopening a session. The caller must durably store
    /// selections alongside its assignment records; this router itself is session-only.
    pub fn restore_assignment_pin(
        &self,
        assignment_id: &str,
        selection: ModelSelection,
    ) -> Result<ModelSelection, ModelPoolError> {
        validate_assignment_id(assignment_id)?;
        let request = ModelRequest {
            model: Some(selection.canonical_id.clone()),
            thinking: selection.thinking,
            minimum_context_window: None,
        };
        let selection = self.inner.registry.resolve_exact(&request)?;
        let mut state = self.lock_state();
        if let Some(existing) = state.pins.get(assignment_id) {
            if existing != &selection {
                return Err(ModelPoolError::PinnedSelectionConflict {
                    assignment: assignment_id.to_owned(),
                    pinned: existing.canonical_id.clone(),
                    requested: selection.canonical_id.clone(),
                });
            }
            return Ok(existing.clone());
        }
        if state.pins.len() >= MAX_PINNED_ASSIGNMENTS {
            return Err(ModelPoolError::AssignmentLimit(MAX_PINNED_ASSIGNMENTS));
        }
        state
            .pins
            .insert(assignment_id.to_owned(), selection.clone());
        Ok(selection)
    }

    pub fn pinned_assignment(&self, assignment_id: &str) -> Option<ModelSelection> {
        self.lock_state().pins.get(assignment_id).cloned()
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, SessionState> {
        self.inner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl SessionState {
    fn preset<'a>(
        &'a self,
        preset: ModelPreset,
        saved_default: &'a ModelSelection,
        saved_cheap: &'a ModelSelection,
    ) -> &'a ModelSelection {
        match preset {
            ModelPreset::Default => self.default_override.as_ref().unwrap_or(saved_default),
            ModelPreset::Cheap => self.cheap_override.as_ref().unwrap_or(saved_cheap),
        }
    }
}

fn selection_with_constraints(
    model: &EligibleModel,
    request: &ModelRequest,
) -> Result<ModelSelection, ModelPoolError> {
    if let Some(thinking) = request.thinking
        && !model.thinking_levels.contains(&thinking)
    {
        return Err(ModelPoolError::UnsupportedThinking {
            model: model.canonical_id.clone(),
            requested: thinking,
        });
    }
    check_context_window(model, request.minimum_context_window)?;
    Ok(ModelSelection {
        canonical_id: model.canonical_id.clone(),
        thinking: request.thinking,
    })
}

fn check_context_window(model: &EligibleModel, minimum: Option<u32>) -> Result<(), ModelPoolError> {
    if let Some(minimum) = minimum {
        match model.context_window {
            Some(available) if available >= minimum => {}
            Some(available) => {
                return Err(ModelPoolError::ContextWindowTooSmall {
                    model: model.canonical_id.clone(),
                    minimum,
                    available,
                });
            }
            None => {
                return Err(ModelPoolError::ContextWindowUnknown {
                    model: model.canonical_id.clone(),
                    minimum,
                });
            }
        }
    }
    Ok(())
}

fn validate_constraints(request: &ModelRequest) -> Result<(), ModelPoolError> {
    if request.minimum_context_window == Some(0) {
        return Err(ModelPoolError::InvalidMinimumContextWindow);
    }
    Ok(())
}

fn one_match<'a>(
    reference: &str,
    mut matches: Vec<&'a EligibleModel>,
) -> Result<&'a EligibleModel, ModelPoolError> {
    matches.sort_by(|left, right| left.canonical_id.cmp(&right.canonical_id));
    matches.dedup_by(|left, right| left.canonical_id == right.canonical_id);
    match matches.as_slice() {
        [only] => Ok(*only),
        _ => Err(ModelPoolError::AmbiguousModel {
            reference: reference.to_owned(),
            matches: matches
                .into_iter()
                .map(|model| model.canonical_id.clone())
                .collect(),
        }),
    }
}

fn fuzzy_model_score(reference: &str, model: &EligibleModel) -> Option<u32> {
    let mut surfaces = Vec::with_capacity(2 + model.aliases.len());
    surfaces.push(model.canonical_id.as_str());
    surfaces.push(model.model_id.as_str());
    surfaces.extend(model.aliases.iter().map(String::as_str));
    surfaces
        .iter()
        .filter_map(|surface| fuzzy_surface_score(reference, surface))
        .min()
}

fn fuzzy_surface_score(reference: &str, surface: &str) -> Option<u32> {
    let query = normalize(reference);
    let surface = normalize(surface);
    let tokens = query
        .split(|character: char| character.is_ascii_whitespace() || character == '/')
        .filter(|token| !token.is_empty())
        .collect::<Vec<_>>();
    if tokens.is_empty() {
        return None;
    }
    let mut total = 0u32;
    for token in tokens {
        let score = if let Some(index) = surface.find(token) {
            if index == 0 { 0 } else { 8 + index as u32 }
        } else {
            let mut cursor = 0usize;
            let mut first = None;
            let mut previous = None;
            for byte in token.bytes() {
                let relative = surface.as_bytes()[cursor..]
                    .iter()
                    .position(|candidate| *candidate == byte)?;
                let index = cursor + relative;
                first.get_or_insert(index);
                previous = Some(index);
                cursor = index + 1;
            }
            let gaps = previous?.saturating_sub(first?) + 1 - token.len();
            32 + gaps as u32 + first.unwrap_or_default() as u32
        };
        total = total.saturating_add(score);
    }
    Some(total)
}

fn parse_canonical(value: &str) -> Option<(&str, &str)> {
    if value.is_empty()
        || value.len() > MAX_REFERENCE_BYTES
        || !value.is_ascii()
        || value.bytes().any(|byte| byte.is_ascii_control())
    {
        return None;
    }
    let (provider, model_id) = value.split_once('/')?;
    if provider.is_empty()
        || model_id.is_empty()
        || model_id.contains('/')
        || !provider
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        || !model_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-:".contains(&byte))
    {
        return None;
    }
    Some((provider, model_id))
}

fn normalized_canonical(provider: &str, model_id: &str) -> String {
    format!("{}/{}", provider.to_ascii_lowercase(), model_id)
}

fn validate_reference(reference: &str) -> Result<(), ModelPoolError> {
    if reference.trim().is_empty()
        || reference.len() > MAX_REFERENCE_BYTES
        || !reference.is_ascii()
        || reference.bytes().any(|byte| byte.is_ascii_control())
        || !reference
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-:/ ".contains(&byte))
    {
        return Err(ModelPoolError::InvalidModelReference);
    }
    Ok(())
}

fn normalize(value: &str) -> String {
    value.trim().to_ascii_lowercase()
}

fn validate_assignment_id(assignment_id: &str) -> Result<(), ModelPoolError> {
    if assignment_id.is_empty()
        || assignment_id.len() > 128
        || !assignment_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._:-".contains(&byte))
    {
        return Err(ModelPoolError::InvalidAssignmentId);
    }
    Ok(())
}

/// Name-derived policy ranking only. It is not model quality, measured intelligence, price,
/// provider support, or an eligibility check. An unfamiliar ID remains unranked (`None`).
pub fn heuristic_model_tier(model_id_or_canonical: &str) -> Option<u8> {
    let id = model_id_or_canonical
        .rsplit_once('/')
        .map_or(model_id_or_canonical, |(_, model_id)| model_id);
    let tokens = id
        .to_ascii_lowercase()
        .split(|character: char| !character.is_ascii_alphanumeric())
        .filter(|token| !token.is_empty())
        .map(str::to_owned)
        .collect::<BTreeSet<_>>();
    if tokens.contains("astra") {
        Some(5)
    } else if tokens.contains("opus") || tokens.contains("sol") {
        Some(4)
    } else if tokens.contains("sonnet") || tokens.contains("terra") || tokens.contains("glm") {
        Some(3)
    } else if tokens.contains("luna") {
        Some(2)
    } else if tokens.contains("mini") || tokens.contains("haiku") || tokens.contains("nano") {
        Some(1)
    } else {
        None
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ModelPoolError {
    InvalidConfiguration(String),
    InvalidModelReference,
    MissingModelReference,
    UnknownModel(String),
    AmbiguousModel {
        reference: String,
        matches: Vec<String>,
    },
    InvalidMinimumContextWindow,
    UnsupportedThinking {
        model: String,
        requested: ThinkingLevel,
    },
    ContextWindowUnknown {
        model: String,
        minimum: u32,
    },
    ContextWindowTooSmall {
        model: String,
        minimum: u32,
        available: u32,
    },
    PresetsMustDiffer,
    PresetUnavailable,
    CoreSelectionCannotCarryThinking {
        model: String,
        requested: ThinkingLevel,
    },
    DuplicateSessionPreset {
        preset: ModelPreset,
        model: String,
    },
    InvalidAssignmentId,
    AssignmentLimit(usize),
    PinnedSelectionConflict {
        assignment: String,
        pinned: String,
        requested: String,
    },
    PinnedThinkingConflict {
        assignment: String,
        pinned: Option<ThinkingLevel>,
        requested: ThinkingLevel,
    },
}

impl fmt::Display for ModelPoolError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidConfiguration(message) => write!(formatter, "{message}"),
            Self::InvalidModelReference => formatter.write_str(
                "model reference must be nonempty, printable ASCII and at most 256 bytes",
            ),
            Self::MissingModelReference => formatter.write_str("a model reference is required"),
            Self::UnknownModel(reference) => write!(
                formatter,
                "model reference {reference:?} is not in the eligible configured model pool"
            ),
            Self::AmbiguousModel { reference, matches } => write!(
                formatter,
                "model reference {reference:?} is ambiguous; use one of: {}",
                matches.join(", ")
            ),
            Self::InvalidMinimumContextWindow => {
                formatter.write_str("minimum context window must be at least 1")
            }
            Self::UnsupportedThinking { model, requested } => write!(
                formatter,
                "model {model:?} cannot satisfy thinking={requested}; the selected adapter does not advertise that capability"
            ),
            Self::ContextWindowUnknown { model, minimum } => write!(
                formatter,
                "model {model:?} has no configured context-window metadata, so context>={minimum} cannot be verified"
            ),
            Self::ContextWindowTooSmall {
                model,
                minimum,
                available,
            } => write!(
                formatter,
                "model {model:?} has configured context window {available}, below required minimum {minimum}"
            ),
            Self::PresetsMustDiffer => {
                formatter.write_str("default and cheap presets must select distinct models")
            }
            Self::PresetUnavailable => {
                formatter.write_str("a configured model preset is not eligible in this session")
            }
            Self::CoreSelectionCannotCarryThinking { model, requested } => write!(
                formatter,
                "Demi's current ProviderSelection cannot carry thinking={requested} for {model:?}"
            ),
            Self::DuplicateSessionPreset { preset, model } => write!(
                formatter,
                "session {preset} preset cannot use {model:?} because it is already the other preset"
            ),
            Self::InvalidAssignmentId => formatter.write_str(
                "assignment ID must be 1-128 ASCII letters, digits, dot, underscore, colon or hyphen",
            ),
            Self::AssignmentLimit(limit) => {
                write!(formatter, "session model pin limit of {limit} assignments reached")
            }
            Self::PinnedSelectionConflict {
                assignment,
                pinned,
                requested,
            } => write!(
                formatter,
                "assignment {assignment:?} is pinned to {pinned:?} and cannot be retargeted to {requested:?}"
            ),
            Self::PinnedThinkingConflict {
                assignment,
                pinned,
                requested,
            } => write!(
                formatter,
                "assignment {assignment:?} has pinned thinking={pinned:?} and cannot change to thinking={requested}"
            ),
        }
    }
}

impl std::error::Error for ModelPoolError {}

#[cfg(test)]
mod tests {
    use super::*;

    fn descriptor(
        canonical_id: &str,
        aliases: &[&str],
        context_window: Option<u32>,
        thinking_levels: &[ThinkingLevel],
    ) -> EligibleModelDescriptor {
        EligibleModelDescriptor {
            canonical_id: canonical_id.into(),
            aliases: aliases.iter().map(|alias| (*alias).into()).collect(),
            context_window,
            thinking_levels: thinking_levels.into(),
        }
    }

    fn fake_registry() -> Arc<ModelRegistrySnapshot> {
        Arc::new(
            ModelRegistrySnapshot::from_eligible(vec![
                descriptor(
                    "openai/model-pro",
                    &["pro", "power model"],
                    Some(200_000),
                    &[ThinkingLevel::Off, ThinkingLevel::High],
                ),
                descriptor(
                    "openai/model-lite",
                    &["lite", "cheap"],
                    Some(64_000),
                    &[ThinkingLevel::Off],
                ),
                descriptor("other/model-pro", &["other-pro"], Some(128_000), &[]),
                descriptor("unknown/model-x", &[], None, &[]),
            ])
            .unwrap(),
        )
    }

    fn selection(registry: &ModelRegistrySnapshot, reference: &str) -> ModelSelection {
        registry
            .resolve(&ModelRequest::new(Some(reference.into())))
            .unwrap()
    }

    fn config_json(default: &str, cheap: &str) -> Vec<u8> {
        format!(
            r#"{{
                "version":1,
                "models":[
                    {{"model":"openai/model-pro","aliases":["pro"],"context_window":200000}},
                    {{"model":"openai/model-lite","aliases":["cheap"],"context_window":64000}},
                    {{"model":"anthropic/claude-sonnet","aliases":["sonnet"]}}
                ],
                "default":"{default}",
                "cheap":"{cheap}"
            }}"#
        )
        .into_bytes()
    }

    #[test]
    fn configured_pool_filters_unsupported_and_unavailable_adapters_without_catalog_io() {
        let config = ModelPoolConfig::from_json(&config_json("pro", "cheap")).unwrap();
        let router = config
            .build_router(ProviderAvailability {
                openai: true,
                codex: false,
            })
            .unwrap();
        let snapshot = router.snapshot();
        assert_eq!(
            snapshot
                .models
                .iter()
                .map(|model| model.canonical_id.as_str())
                .collect::<Vec<_>>(),
            ["openai/model-lite", "openai/model-pro"]
        );
        assert!(
            snapshot
                .models
                .iter()
                .all(|model| model.thinking_levels.is_empty())
        );

        let unavailable = config.build_router(ProviderAvailability::default());
        assert!(matches!(unavailable, Err(ModelPoolError::UnknownModel(_))));
    }

    #[test]
    fn canonical_model_id_alias_and_fuzzy_resolution_are_deterministic() {
        let registry = fake_registry();
        assert_eq!(
            selection(&registry, "openai/model-pro").canonical_id(),
            "openai/model-pro"
        );
        assert_eq!(
            selection(&registry, "power model").canonical_id(),
            "openai/model-pro"
        );
        assert_eq!(
            selection(&registry, "powermod").canonical_id(),
            "openai/model-pro"
        );
        assert_eq!(
            selection(&registry, "model-lite").canonical_id(),
            "openai/model-lite"
        );
        assert_eq!(
            selection(&registry, "openai/model-pro")
                .provider_selection()
                .unwrap()
                .provider,
            "openai"
        );
    }

    #[test]
    fn exact_alias_and_fuzzy_collisions_report_sorted_ambiguity() {
        let registry = ModelRegistrySnapshot::from_eligible(vec![
            descriptor("openai/model-a", &["shared"], None, &[]),
            descriptor("openai/model-b", &["shared"], None, &[]),
        ])
        .unwrap();
        let alias_error = registry
            .resolve(&ModelRequest::new(Some("shared".into())))
            .unwrap_err();
        assert_eq!(
            alias_error.to_string(),
            "model reference \"shared\" is ambiguous; use one of: openai/model-a, openai/model-b"
        );

        let model_id_error = fake_registry()
            .resolve(&ModelRequest::new(Some("model-pro".into())))
            .unwrap_err();
        assert!(matches!(
            model_id_error,
            ModelPoolError::AmbiguousModel { .. }
        ));

        let fuzzy_error = fake_registry()
            .resolve(&ModelRequest::new(Some("model".into())))
            .unwrap_err();
        assert!(matches!(fuzzy_error, ModelPoolError::AmbiguousModel { .. }));
        let message = fuzzy_error.to_string();
        assert!(message.find("openai/model-lite") < message.find("openai/model-pro"));
    }

    #[test]
    fn unknown_models_are_not_synthesized_or_substituted() {
        let error = fake_registry()
            .resolve(&ModelRequest::new(Some(
                "not-a-real-configured-model".into(),
            )))
            .unwrap_err();
        assert!(matches!(error, ModelPoolError::UnknownModel(_)));
        assert!(error.to_string().contains("eligible configured model pool"));
    }

    #[test]
    fn constraints_fail_closed_for_unknown_context_and_unsupported_thinking() {
        let registry = fake_registry();
        let unknown_context = registry
            .resolve(
                &ModelRequest::new(Some("unknown/model-x".into())).with_minimum_context_window(1),
            )
            .unwrap_err();
        assert!(matches!(
            unknown_context,
            ModelPoolError::ContextWindowUnknown { .. }
        ));
        let too_small = registry
            .resolve(&ModelRequest::new(Some("lite".into())).with_minimum_context_window(100_000))
            .unwrap_err();
        assert!(matches!(
            too_small,
            ModelPoolError::ContextWindowTooSmall { .. }
        ));
        let unsupported = registry
            .resolve(&ModelRequest::new(Some("lite".into())).with_thinking(ThinkingLevel::High))
            .unwrap_err();
        assert!(matches!(
            unsupported,
            ModelPoolError::UnsupportedThinking { .. }
        ));
        let thinking_selection = registry
            .resolve(&ModelRequest::new(Some("pro".into())).with_thinking(ThinkingLevel::High))
            .unwrap();
        assert!(thinking_selection.provider_selection().is_err());
        assert!(
            registry
                .resolve(
                    &ModelRequest::new(Some("pro".into())).with_minimum_context_window(200_000)
                )
                .is_ok()
        );
        assert!(matches!(
            registry.resolve(&ModelRequest::new(Some("pro".into())).with_minimum_context_window(0)),
            Err(ModelPoolError::InvalidMinimumContextWindow)
        ));
    }

    #[test]
    fn id_tiers_are_only_a_heuristic_and_unfamiliar_models_are_unranked() {
        assert_eq!(heuristic_model_tier("provider/claude-3-opus"), Some(4));
        assert_eq!(heuristic_model_tier("gpt-4.1-mini"), Some(1));
        assert_eq!(heuristic_model_tier("novel-enterprise-2026"), None);
        assert_eq!(heuristic_model_tier("GLM-5"), Some(3));
    }

    fn test_router() -> SessionModelRouter {
        let registry = fake_registry();
        SessionModelRouter::new(
            Arc::clone(&registry),
            selection(&registry, "openai/model-pro"),
            selection(&registry, "openai/model-lite"),
        )
        .unwrap()
    }

    #[test]
    fn overrides_are_session_only_and_do_not_collapse_named_presets() {
        let router = test_router();
        let before = router.snapshot();
        assert_eq!(before.effective_default.canonical_id(), "openai/model-pro");
        router
            .set_session_override(ModelPreset::Default, "other/model-pro")
            .unwrap();
        assert_eq!(
            router.effective_preset(ModelPreset::Default).canonical_id(),
            "other/model-pro"
        );
        assert!(matches!(
            router.set_session_override(ModelPreset::Cheap, "other/model-pro"),
            Err(ModelPoolError::DuplicateSessionPreset { .. })
        ));
        assert_eq!(
            router.snapshot().saved_default.canonical_id(),
            "openai/model-pro"
        );
        router.clear_session_override(ModelPreset::Default).unwrap();
        assert_eq!(
            router.effective_preset(ModelPreset::Default).canonical_id(),
            "openai/model-pro"
        );
    }

    #[test]
    fn default_change_affects_future_turns_and_assignments_but_not_existing_pins() {
        let router = test_router();
        let original = router
            .pin_assignment("worker-1", ModelPreset::Default, &ModelRequest::default())
            .unwrap();
        assert_eq!(original.canonical_id(), "openai/model-pro");
        router
            .set_session_override(ModelPreset::Default, "other/model-pro")
            .unwrap();
        assert_eq!(
            router
                .select_for_foreground_turn(ModelPreset::Default, &ModelRequest::default())
                .unwrap()
                .canonical_id(),
            "other/model-pro"
        );
        assert_eq!(
            router
                .pin_assignment("worker-1", ModelPreset::Cheap, &ModelRequest::default())
                .unwrap(),
            original
        );
        assert_eq!(
            router
                .pin_assignment("worker-2", ModelPreset::Default, &ModelRequest::default())
                .unwrap()
                .canonical_id(),
            "other/model-pro"
        );
        assert_eq!(router.pinned_assignment("worker-1").unwrap(), original);
    }

    #[test]
    fn explicit_assignment_model_is_pinned_and_cannot_be_retargeted_or_restored_loosely() {
        let router = test_router();
        let explicit = ModelRequest::new(Some("other/model-pro".into()));
        let pinned = router
            .pin_assignment("advisor-1", ModelPreset::Default, &explicit)
            .unwrap();
        assert_eq!(pinned.canonical_id(), "other/model-pro");
        let conflict = router
            .pin_assignment(
                "advisor-1",
                ModelPreset::Default,
                &ModelRequest::new(Some("openai/model-pro".into())),
            )
            .unwrap_err();
        assert!(matches!(
            conflict,
            ModelPoolError::PinnedSelectionConflict { .. }
        ));

        let reopened = test_router();
        assert_eq!(
            reopened
                .restore_assignment_pin("advisor-1", pinned.clone())
                .unwrap(),
            pinned
        );
        assert!(matches!(
            reopened.restore_assignment_pin(
                "advisor-1",
                selection(&reopened.registry(), "openai/model-pro")
            ),
            Err(ModelPoolError::PinnedSelectionConflict { .. })
        ));
    }

    #[test]
    fn restored_assignment_pins_require_exact_identity_and_recheck_constraints() {
        let old_registry = ModelRegistrySnapshot::from_eligible(vec![descriptor(
            "openai/Proto-Pro",
            &[],
            Some(200_000),
            &[ThinkingLevel::High],
        )])
        .unwrap();
        let old_pin = old_registry
            .resolve_exact(&ModelRequest {
                model: Some("openai/Proto-Pro".into()),
                thinking: Some(ThinkingLevel::High),
                minimum_context_window: Some(150_000),
            })
            .unwrap();

        let reopened_registry = Arc::new(
            ModelRegistrySnapshot::from_eligible(vec![
                descriptor(
                    "openai/proto-pro",
                    &[],
                    Some(200_000),
                    &[ThinkingLevel::High],
                ),
                descriptor("openai/model-lite", &[], Some(64_000), &[]),
            ])
            .unwrap(),
        );
        let default = reopened_registry
            .resolve_exact(&ModelRequest::new(Some("openai/proto-pro".into())))
            .unwrap();
        let cheap = reopened_registry
            .resolve_exact(&ModelRequest::new(Some("openai/model-lite".into())))
            .unwrap();
        let router =
            SessionModelRouter::new(Arc::clone(&reopened_registry), default, cheap).unwrap();
        assert_eq!(
            reopened_registry
                .resolve(&ModelRequest::new(Some("proto pro".into())))
                .unwrap()
                .canonical_id(),
            "openai/proto-pro",
            "fuzzy resolution remains available for new user requests"
        );

        assert!(matches!(
            router.restore_assignment_pin("case-changed", old_pin.clone()),
            Err(ModelPoolError::UnknownModel(model)) if model == "openai/Proto-Pro"
        ));
        assert_eq!(router.pinned_assignment("case-changed"), None);

        let restored = reopened_registry
            .resolve_exact(&ModelRequest {
                model: Some("openai/proto-pro".into()),
                thinking: Some(ThinkingLevel::High),
                minimum_context_window: Some(150_000),
            })
            .unwrap();
        assert_eq!(
            router
                .restore_assignment_pin("same-pin", restored.clone())
                .unwrap(),
            restored
        );
        assert_eq!(
            router
                .restore_assignment_pin("same-pin", restored.clone())
                .unwrap(),
            restored,
            "reopening the identical exact pin is idempotent"
        );

        assert!(matches!(
            reopened_registry.resolve_exact(&ModelRequest {
                model: Some("openai/proto-pro".into()),
                thinking: Some(ThinkingLevel::High),
                minimum_context_window: Some(200_001),
            }),
            Err(ModelPoolError::ContextWindowTooSmall { .. })
        ));
        assert!(matches!(
            router.restore_assignment_pin(
                "unsupported-thinking",
                ModelSelection {
                    canonical_id: "openai/proto-pro".into(),
                    thinking: Some(ThinkingLevel::Max),
                },
            ),
            Err(ModelPoolError::UnsupportedThinking {
                requested: ThinkingLevel::Max,
                ..
            })
        ));
    }

    #[test]
    fn configuration_rejects_credentials_unknown_fields_and_invalid_presets() {
        let with_secret = br#"{"version":1,"models":[{"model":"openai/a"}],"default":"a","cheap":"openai/a","api_key":"must-not-appear"}"#;
        let error = ModelPoolConfig::from_json(with_secret).unwrap_err();
        assert!(!error.to_string().contains("must-not-appear"));
        assert!(
            ModelPoolConfig::from_json(&config_json("missing", "cheap"))
                .unwrap()
                .build_router(ProviderAvailability {
                    openai: true,
                    codex: false
                })
                .is_err()
        );
        assert!(matches!(
            ModelPoolConfig::from_json(&config_json("pro", "pro"))
                .unwrap()
                .build_router(ProviderAvailability {
                    openai: true,
                    codex: false
                }),
            Err(ModelPoolError::PresetsMustDiffer)
        ));
        assert!(ModelPoolConfig::from_json(
            br#"{"version":1,"models":[{"model":"openai/a","context_window":0}],"default":"a","cheap":"openai/a"}"#
        )
        .is_err());
        let long_id = "x".repeat(MAX_OPENAI_MODEL_ID_BYTES + 1);
        let oversized_model = format!(
            r#"{{"version":1,"models":[{{"model":"openai/{long_id}"}}],"default":"a","cheap":"openai/a"}}"#
        );
        assert!(ModelPoolConfig::from_json(oversized_model.as_bytes()).is_err());
    }
}
