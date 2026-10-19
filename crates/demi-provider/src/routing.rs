//! Actual per-turn routing. Selection is frozen by the core before intent and all
//! wire dispatch uses that request identity; mutable session defaults are never reread.
use crate::model_pool::{ModelPreset, ModelRequest, SessionModelRouter, ThinkingLevel};
use async_trait::async_trait;
use demi_core::{
    Provider, ProviderErrorKind, ProviderFailure, ProviderProgress, ProviderRequest,
    ProviderSelection, TurnOutcome, TurnResult, Work,
    tasks::{TaskModel, TaskModelRequest},
};
use std::{collections::HashMap, sync::Arc};
use tokio::sync::broadcast;

pub struct RoutedProvider {
    router: SessionModelRouter,
    adapters: HashMap<String, Arc<dyn Provider>>,
    foreground_preset: std::sync::Mutex<ModelPreset>,
    foreground_constraints: TaskModelRequest,
}
impl RoutedProvider {
    pub fn new(
        router: SessionModelRouter,
        adapters: HashMap<String, Arc<dyn Provider>>,
        foreground_preset: ModelPreset,
        foreground_constraints: TaskModelRequest,
    ) -> anyhow::Result<Self> {
        for model in router.registry().models() {
            let adapter = adapters
                .get(model.canonical_id())
                .ok_or_else(|| anyhow::anyhow!("eligible model has no installed adapter"))?;
            anyhow::ensure!(
                adapter.selection()
                    == Some(ProviderSelection {
                        provider: model.provider().into(),
                        model: model.model_id().into()
                    }),
                "adapter model differs from eligible snapshot"
            );
        }
        anyhow::ensure!(
            foreground_constraints.model.is_none() && !foreground_constraints.cheap,
            "select the initial foreground through a session preset; constraints may specify thinking/context only"
        );
        let provider = Self {
            router,
            adapters,
            foreground_preset: std::sync::Mutex::new(foreground_preset),
            foreground_constraints,
        };
        provider
            .resolve(&provider.foreground_constraints, foreground_preset)
            .map_err(anyhow::Error::msg)?;
        Ok(provider)
    }
    pub fn router(&self) -> &SessionModelRouter {
        &self.router
    }
    /// Validate the actual foreground constraints before changing a preset. A
    /// failed UI command cannot leave an unusable default that fails next turn.
    pub fn set_session_override(
        &self,
        preset: ModelPreset,
        reference: &str,
    ) -> Result<crate::model_pool::ModelSelection, String> {
        let changes_foreground = preset == ModelPreset::Default
            || preset
                == *self
                    .foreground_preset
                    .lock()
                    .expect("foreground preset poisoned");
        let mut request = if changes_foreground {
            self.foreground_constraints.clone()
        } else {
            TaskModelRequest::default()
        };
        request.model = Some(reference.into());
        self.resolve(&request, preset)?;
        let selected = self
            .router
            .set_session_override(preset, reference)
            .map_err(|e| e.to_string())?;
        if preset == ModelPreset::Default {
            *self
                .foreground_preset
                .lock()
                .expect("foreground preset poisoned") = preset;
        }
        Ok(selected)
    }
    pub fn foreground_model(&self) -> Result<TaskModel, String> {
        self.resolve(
            &self.foreground_constraints,
            *self
                .foreground_preset
                .lock()
                .expect("foreground preset poisoned"),
        )
    }
    fn resolve(
        &self,
        request: &TaskModelRequest,
        preset: ModelPreset,
    ) -> Result<TaskModel, String> {
        let request_pool = pool_request(request)?;
        let selected = self
            .router
            .select_for_foreground_turn(preset, &request_pool)
            .map_err(|e| e.to_string())?;
        let selection = selected.provider_selection().map_err(|e| e.to_string())?;
        if !self.adapters.contains_key(selected.canonical_id()) {
            return Err("The selected model has no installed adapter".into());
        }
        Ok(TaskModel {
            selection,
            thinking: request.thinking.clone(),
            minimum_context_window: request.minimum_context_window,
        })
    }
}

fn pool_request(request: &TaskModelRequest) -> Result<ModelRequest, String> {
    let thinking=match request.thinking.as_deref() {
        None=>None,Some("off")=>Some(ThinkingLevel::Off),Some("minimal")=>Some(ThinkingLevel::Minimal),Some("low")=>Some(ThinkingLevel::Low),Some("medium")=>Some(ThinkingLevel::Medium),Some("high")=>Some(ThinkingLevel::High),Some("xhigh")=>Some(ThinkingLevel::Xhigh),Some("max")=>Some(ThinkingLevel::Max),Some(_)=>return Err("Thinking must be off/minimal/low/medium/high/xhigh/max; this adapter currently supports no thinking control".into()),
    };
    Ok(ModelRequest {
        model: request.model.clone(),
        thinking,
        minimum_context_window: request.minimum_context_window,
    })
}

#[async_trait]
impl Provider for RoutedProvider {
    fn ledger_metadata(&self) -> (&str, &str, &str) {
        ("session-model-router", "1", "billable-explicit-retry")
    }
    fn selection_for_work(
        &self,
        _work: &Work,
        pin: Option<&TaskModel>,
    ) -> anyhow::Result<Option<ProviderSelection>> {
        if let Some(pin) = pin {
            self.validate_task_model(pin).map_err(anyhow::Error::msg)?;
            return Ok(Some(pin.selection.clone()));
        }
        Ok(Some(
            self.foreground_model()
                .map_err(anyhow::Error::msg)?
                .selection,
        ))
    }
    fn validate_task_model(&self, pin: &TaskModel) -> Result<(), String> {
        let request = pool_request(&TaskModelRequest {
            model: Some(format!(
                "{}/{}",
                pin.selection.provider, pin.selection.model
            )),
            thinking: pin.thinking.clone(),
            minimum_context_window: pin.minimum_context_window,
            cheap: false,
        })?;
        let selected = self
            .router
            .registry()
            .resolve_exact(&request)
            .map_err(|e| e.to_string())?;
        // The wire contract still cannot carry thinking controls. Do not accept
        // one merely because a custom registry descriptor advertises it.
        let selection = selected.provider_selection().map_err(|e| e.to_string())?;
        if selection != pin.selection || !self.adapters.contains_key(selected.canonical_id()) {
            return Err("The pinned model has no installed adapter".into());
        }
        Ok(())
    }
    fn resolve_task_model(&self, request: &TaskModelRequest) -> Result<TaskModel, String> {
        self.resolve(
            request,
            if request.cheap {
                ModelPreset::Cheap
            } else {
                ModelPreset::Default
            },
        )
    }
    fn task_model_catalog(&self) -> demi_core::tasks::TaskModelCatalog {
        let snapshot = self.router.snapshot();
        demi_core::tasks::TaskModelCatalog {
            default: snapshot.effective_default.provider_selection().ok(),
            cheap: snapshot.effective_cheap.provider_selection().ok(),
            models: self
                .router
                .registry()
                .models()
                .iter()
                .map(|model| demi_core::tasks::TaskModelOption {
                    selection: ProviderSelection {
                        provider: model.provider().into(),
                        model: model.model_id().into(),
                    },
                    context_window: model.context_window(),
                    // The current core/wire cannot carry thinking controls, even if
                    // a custom registry descriptor advertises one in isolation.
                    thinking_levels: Vec::new(),
                })
                .collect(),
        }
    }
    async fn turn(&self, _work: Work) -> anyhow::Result<TurnOutcome> {
        anyhow::bail!("routed providers require a frozen typed request")
    }
    async fn turn_request(
        &self,
        work: Work,
        request: Option<ProviderRequest>,
        progress: broadcast::Sender<ProviderProgress>,
    ) -> Result<TurnResult, ProviderFailure> {
        let request =
            request.ok_or_else(|| ProviderFailure::new(ProviderErrorKind::InvalidRequest))?;
        let key = format!("{}/{}", request.selection.provider, request.selection.model);
        let adapter = self
            .adapters
            .get(&key)
            .ok_or_else(|| ProviderFailure::new(ProviderErrorKind::InvalidRequest))?;
        adapter.turn_request(work, Some(request), progress).await
    }
}
