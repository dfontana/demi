//! Explicit ChatGPT subscription route. No OpenAI API-key or backend fallback.
pub mod auth;
use async_trait::async_trait;
use auth::CodexAuth;
use demi_core::{
    Provider, ProviderErrorKind, ProviderFailure, ProviderProgress, ProviderRequest,
    ProviderSelection, TurnOutcome, TurnResult, Work,
};
use std::sync::Arc;
use tokio::sync::broadcast;

pub struct CodexProvider {
    model: String,
    auth: Arc<CodexAuth>,
    #[cfg(test)]
    endpoint: Option<String>,
}
impl CodexProvider {
    pub fn new(model: &str, auth: Arc<CodexAuth>) -> Result<Self, ProviderFailure> {
        if !super::valid_model(model) {
            return Err(ProviderFailure::new(ProviderErrorKind::InvalidRequest));
        }
        Ok(Self {
            model: model.into(),
            auth,
            #[cfg(test)]
            endpoint: None,
        })
    }
    pub async fn invoke(
        &self,
        request: ProviderRequest,
        progress: broadcast::Sender<ProviderProgress>,
    ) -> Result<demi_core::ProviderResponse, ProviderFailure> {
        // Auth resolution belongs to this user-requested provider effect, never startup.
        // The same deadline covers waiting for refresh and the Responses request.
        tokio::time::timeout(super::DEADLINE, async {
            if Some(request.selection.clone()) != self.selection() {
                return Err(ProviderFailure::new(ProviderErrorKind::InvalidRequest));
            }
            // A local missing/unusable session is not an observed provider HTTP 401.
            // Keep the core failure coarse; host UI state carries the fixed /login guidance.
            let credential = self
                .auth
                .credential()
                .await
                .map_err(|_| ProviderFailure::new(ProviderErrorKind::InvalidRequest))?;
            let token = credential.token.clone();
            let adapter = super::OpenAiProvider::codex_session(&self.model, credential)?;
            #[cfg(test)]
            let adapter = if let Some(endpoint) = &self.endpoint {
                let mut adapter = adapter;
                adapter.endpoint = endpoint.clone();
                adapter.client = rig_reqwest::reqwest::Client::builder()
                    .no_proxy()
                    .build()
                    .unwrap();
                adapter
            } else {
                adapter
            };
            let result = adapter.invoke(request, progress).await;
            if result
                .as_ref()
                .is_err_and(|error| error.http_status == Some(401))
            {
                self.auth.require_login(&token).await;
            }
            result
        })
        .await
        .unwrap_or_else(|_| Err(ProviderFailure::new(ProviderErrorKind::Deadline)))
    }
}
#[async_trait]
impl Provider for CodexProvider {
    fn ledger_metadata(&self) -> (&str, &str, &str) {
        (
            "openai-codex",
            "responses-v1",
            "subscription-explicit-retry",
        )
    }
    fn selection(&self) -> Option<ProviderSelection> {
        Some(ProviderSelection {
            provider: "openai-codex".into(),
            model: self.model.clone(),
        })
    }
    async fn turn(&self, _: Work) -> anyhow::Result<TurnOutcome> {
        anyhow::bail!("Codex requires a frozen typed request; sign in with /login if needed")
    }
    async fn turn_request(
        &self,
        _: Work,
        request: Option<ProviderRequest>,
        progress: broadcast::Sender<ProviderProgress>,
    ) -> Result<TurnResult, ProviderFailure> {
        let response = self
            .invoke(
                request.ok_or_else(|| ProviderFailure::new(ProviderErrorKind::InvalidRequest))?,
                progress,
            )
            .await?;
        Ok(TurnResult {
            outcome: TurnOutcome::Reply(response.text.clone()),
            response: Some(response),
        })
    }
}

#[cfg(test)]
mod fixture;
#[cfg(test)]
mod tests;
